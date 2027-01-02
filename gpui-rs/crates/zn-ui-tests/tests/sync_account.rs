//! Settings > Sync: the zotero.org account (API key, account name, permissions), removing the
//! key, switching accounts, and the sync settings that survive a restart.
//!
//! Every key check talks to a loopback `tiny_http` server, so no test touches zotero.org, and the
//! key is kept in memory, so no test touches the real system keychain.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use gpui::{px, size, AppContext as _, Entity, TestAppContext};
use serde_json::{json, Value};
use zn_base::error::CoreResult;
use zn_gpui_app::ZincApp;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
use zn_services::ZoteroSyncConfig;
use zn_sync::websync::state::{get_state, set_state};
use zn_ui_state::{
    ActiveDialog, AppState, MemoryZoteroKeyStore, MenuAction, SyncConflictChoice, SyncFileStorage, SyncPartner,
    SyncFilesMode, WebDavCheck,
    ZoteroKeyStore as _,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

/// A loopback `/keys/current` server: one reply per expected request, and the requests it saw.
struct KeysServer {
    port: u16,
    seen: Arc<Mutex<Vec<(String, String)>>>,
    _thread: JoinHandle<()>,
}

impl KeysServer {
    fn start(replies: Vec<(u16, Value)>) -> Self {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("bind loopback server");
        let port = server.server_addr().to_ip().expect("ip address").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let thread = thread::spawn(move || {
            // Bounded: the thread always ends, even when a test fails before every reply is used.
            for (status, body) in replies {
                let Ok(request) = server.recv() else {
                    break;
                };
                let key = request
                    .headers()
                    .iter()
                    .find(|header| header.field.equiv("Zotero-API-Key"))
                    .map(|header| header.value.as_str().to_owned())
                    .unwrap_or_default();
                log.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push((request.url().to_owned(), key));
                let content_type =
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .expect("header");
                let _ = request.respond(
                    tiny_http::Response::from_string(body.to_string())
                        .with_status_code(status)
                        .with_header(content_type),
                );
            }
        });
        Self {
            port,
            seen,
            _thread: thread,
        }
    }

    fn requests(&self) -> Vec<(String, String)> {
        self.seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// What `/keys/current` says about a key: its account and what the key may do.
fn key_of(user_id: i64, write: bool, files: bool, writable_group: Option<u64>) -> Value {
    let mut groups = serde_json::Map::new();
    if let Some(group) = writable_group {
        groups.insert(group.to_string(), json!({ "library": true, "write": true }));
    }
    json!({
        "key": "ABCDEFGHIJKLMNOP",
        "userID": user_id,
        "username": "Ada Lovelace",
        "access": {
            "user": { "library": true, "write": write, "files": files },
            "groups": groups,
        }
    })
}

fn open_state(
    cx: &mut TestAppContext,
    fixture: &TempLibraryFixture,
    store: &Arc<MemoryZoteroKeyStore>,
    server: &KeysServer,
) -> Entity<AppState> {
    let mut state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open the throwaway library");
    // The key is kept in memory: the real system keychain is never read or written.
    state.set_zotero_key_store(store.clone());
    // The key check goes to the loopback server.
    state.set_zotero_api_base(format!("http://127.0.0.1:{}", server.port));
    cx.update(|cx| cx.new(|_| state))
}

fn connect(cx: &mut TestAppContext, state: &Entity<AppState>, key: &str, switch: bool) {
    state.update(cx, |st, cx| {
        st.connect_zotero_sync_account(key.to_owned(), switch, cx)
    });
    wait_until_idle(cx, state);
}

/// Run the loopback key check to its end: the account control stops being busy.
fn wait_until_idle(cx: &mut TestAppContext, state: &Entity<AppState>) {
    for _ in 0..300 {
        cx.run_until_parked();
        if !cx.read(|cx| state.read(cx).zotero_sync_account().busy) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the key check did not finish");
}

fn saved_account(fixture: &TempLibraryFixture) -> String {
    std::fs::read_to_string(fixture.appdata_dir.join("sync-account.json")).unwrap_or_default()
}

/// A valid key links the library to its account: the name and what the key may do are shown, the key
/// goes to the key store, and the saved file names the account but never the key.
#[gpui::test]
fn valid_key_links_the_account_and_shows_permissions(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-account-valid").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = KeysServer::start(vec![(200, key_of(1001, true, true, Some(7)))]);
    let store = Arc::new(MemoryZoteroKeyStore::new(None));
    let state = open_state(cx, &fixture, &store, &server);

    assert!(
        !cx.read(|cx| state.read(cx).zotero_sync_account().key_set),
        "nothing is linked before a key is entered"
    );
    connect(cx, &state, "  secret-key-1  ", false);

    let account = cx.read(|cx| state.read(cx).zotero_sync_account());
    assert!(
        account.busy == false && account.error.is_none(),
        "{:?}",
        account.error
    );
    assert!(account.key_set, "the key is kept");
    assert_eq!(account.user_id, 1001);
    assert_eq!(account.username, "Ada Lovelace");
    assert_eq!(account.account_label(), "Ada Lovelace (user 1001)");
    assert!(account.can_write, "zotero.org said this key may write");
    assert!(account.files_access);
    assert_eq!(
        account.writable_groups, 1,
        "one group library may be written"
    );
    assert!(account.permission_notes().is_empty());

    assert_eq!(
        store.value().as_deref(),
        Some("secret-key-1"),
        "trimmed key stored"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).zotero_api_key()).as_deref(),
        Some("secret-key-1")
    );

    let requests = server.requests();
    assert_eq!(requests.len(), 1, "one check: {requests:?}");
    let (path, header) = &requests[0];
    assert_eq!(
        path, "/keys/current",
        "the key is checked with /keys/current"
    );
    assert_eq!(header, "secret-key-1", "the key travels in Zotero-API-Key");

    // The account name is saved; the key itself is never written to the file.
    let saved = saved_account(&fixture);
    assert!(saved.contains("\"userId\": 1001"), "{saved}");
    assert!(saved.contains("Ada Lovelace"), "{saved}");
    assert!(
        !saved.contains("secret-key-1"),
        "the key is not in a file: {saved}"
    );
}

/// A read-only key without file access is kept, and says in plain words what it cannot do.
#[gpui::test]
fn read_only_key_is_kept_with_a_plain_permission_note(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-account-read-only").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = KeysServer::start(vec![(200, key_of(1002, false, false, None))]);
    let store = Arc::new(MemoryZoteroKeyStore::new(None));
    let state = open_state(cx, &fixture, &store, &server);

    connect(cx, &state, "read-only-key", false);

    let account = cx.read(|cx| state.read(cx).zotero_sync_account());
    assert!(account.key_set, "a read-only key still links the account");
    assert_eq!(account.user_id, 1002);
    assert!(!account.can_write);
    assert!(!account.files_access);
    assert_eq!(account.writable_groups, 0);
    assert_eq!(
        account.permission_notes(),
        [
            "This key can only read the library; sending changes needs write access.",
            "This key has no file access; attachment files cannot be synced.",
        ]
    );
    assert_eq!(store.value().as_deref(), Some("read-only-key"));
}

/// A rejected key links nothing: a plain error is shown, no key is kept, and an account that was
/// linked before is left alone.
#[gpui::test]
fn rejected_key_links_nothing_and_says_so(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-account-rejected").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = KeysServer::start(vec![(403, json!({ "error": "denied" }))]);
    let store = Arc::new(MemoryZoteroKeyStore::new(None));
    let state = open_state(cx, &fixture, &store, &server);
    assert!(!cx.read(|cx| state.read(cx).zotero_sync_account().key_set));

    connect(cx, &state, "wrong-key", false);

    let account = cx.read(|cx| state.read(cx).zotero_sync_account());
    assert!(!account.key_set, "a rejected key is not kept");
    assert_eq!(account.user_id, 0);
    assert_eq!(
        account.error.as_deref(),
        Some("zotero.org rejected that API key"),
        "the error says what happened, and cannot echo the key"
    );
    assert!(
        !account
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("wrong-key"),
        "the error never repeats the key"
    );
    assert_eq!(store.value(), None, "nothing reaches the key store");
    assert!(saved_account(&fixture).is_empty(), "nothing is saved");
    assert_eq!(server.requests().len(), 1);
}

/// Removing the key clears the key store and the account name; the sync settings stay.
#[gpui::test]
fn remove_key_clears_the_key_and_keeps_the_settings(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-account-remove").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = KeysServer::start(vec![(200, key_of(1003, true, true, None))]);
    let store = Arc::new(MemoryZoteroKeyStore::new(None));
    let state = open_state(cx, &fixture, &store, &server);

    connect(cx, &state, "key-to-remove", false);
    state.update(cx, |st, cx| {
        st.set_zotero_sync_files(SyncFilesMode::Off, cx);
    });
    assert!(cx.read(|cx| state.read(cx).zotero_sync_account().key_set));

    state.update(cx, |st, cx| st.remove_zotero_sync_account_key(cx));

    let account = cx.read(|cx| state.read(cx).zotero_sync_account());
    assert!(!account.key_set, "the key was removed");
    assert_eq!(account.user_id, 0);
    assert!(account.username.is_empty());
    assert_eq!(store.value(), None, "the key store is empty");
    assert_eq!(
        account.settings.files,
        SyncFilesMode::Off,
        "the sync settings stay after the key is removed"
    );
    // The saved file no longer names the account.
    let saved = saved_account(&fixture);
    assert!(saved.contains("\"userId\": 0"), "{saved}");
    assert!(!saved.contains("Ada Lovelace"), "{saved}");
}

/// The sync settings survive a restart, and a key that is gone elsewhere means the account is not
/// linked, whatever the saved file still says.
#[gpui::test]
fn settings_survive_a_restart_and_a_missing_key_unlinks(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-account-restart").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = KeysServer::start(vec![(200, key_of(1004, true, true, None))]);
    let store = Arc::new(MemoryZoteroKeyStore::new(None));
    let state = open_state(cx, &fixture, &store, &server);

    connect(cx, &state, "kept-key", false);
    state.update(cx, |st, cx| {
        st.set_zotero_sync_push(false, cx);
        st.set_zotero_sync_files(SyncFilesMode::Sync, cx);
        st.set_zotero_sync_automatically(false, cx);
        st.set_zotero_sync_full_text(false, cx);
        st.set_zotero_sync_conflicts(SyncConflictChoice::Both, cx);
    });
    let config = cx.read(|cx| state.read(cx).web_sync_config("kept-key"));
    assert!(!config.push, "the sync follows the saved setting");
    assert_eq!(config.files.as_str(), "sync");

    // Reopen the library with the same key store: the account and every setting come back.
    let reopened = open_state(cx, &fixture, &store, &server);
    let account = cx.read(|cx| reopened.read(cx).zotero_sync_account());
    assert!(account.key_set, "the saved key is still there");
    assert_eq!(account.user_id, 1004);
    assert_eq!(account.username, "Ada Lovelace");
    assert!(!account.settings.push);
    assert_eq!(account.settings.files, SyncFilesMode::Sync);
    assert!(!account.settings.automatically);
    assert!(!account.settings.full_text);
    assert_eq!(account.settings.conflicts, SyncConflictChoice::Both);

    // A key that is gone (removed elsewhere) means nothing is linked; the settings stay.
    store.delete().unwrap();
    let third = open_state(cx, &fixture, &store, &server);
    let account = cx.read(|cx| third.read(cx).zotero_sync_account());
    assert!(!account.key_set, "no key, nothing linked");
    assert_eq!(account.user_id, 0);
    assert!(
        !account.settings.automatically,
        "the settings the person saved are still there"
    );
}

/// A key of another zotero.org account is refused until the person confirms the switch; confirming
/// links the new account and nothing in the library is deleted.
#[gpui::test]
fn another_account_needs_the_switch_step(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-account-switch").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = KeysServer::start(vec![
        (200, key_of(2001, true, true, None)),
        (200, key_of(2002, true, true, None)),
        // Confirming the switch checks the second key again.
        (200, key_of(2002, true, true, None)),
    ]);
    let store = Arc::new(MemoryZoteroKeyStore::new(None));
    let state = open_state(cx, &fixture, &store, &server);

    connect(cx, &state, "first-account-key", false);
    assert_eq!(
        cx.read(|cx| state.read(cx).zotero_sync_account().user_id),
        2001
    );
    // As a sync leaves it.
    cx.read(|cx| {
        let db = state.read(cx).db();
        set_state(db, "web_bound_user_id", Some("2001")).unwrap();
        set_state(db, "web_library_version", Some("90")).unwrap();
    });

    // The second key is valid, but it belongs to another account: one more step is needed.
    connect(cx, &state, "second-account-key", false);
    {
        let account = cx.read(|cx| state.read(cx).zotero_sync_account());
        assert_eq!(account.user_id, 2001, "the linked account is unchanged");
        assert!(account.other_account, "the switch is offered");
        assert!(
            account
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("Switching accounts takes one more step"),
            "{:?}",
            account.error
        );
        assert_eq!(
            store.value().as_deref(),
            Some("first-account-key"),
            "the old key is untouched"
        );
    }

    // The person confirms: the library is linked to the new account.
    state.update(cx, |st, cx| st.switch_zotero_sync_account(cx));
    wait_until_idle(cx, &state);
    let account = cx.read(|cx| state.read(cx).zotero_sync_account());
    assert_eq!(account.user_id, 2002, "the new account is linked");
    assert!(!account.other_account);
    assert!(account.error.is_none());
    assert_eq!(store.value().as_deref(), Some("second-account-key"));
    cx.read(|cx| {
        let db = state.read(cx).db();
        for name in ["web_bound_user_id", "web_library_version"] {
            assert_eq!(get_state(db, name).unwrap(), None, "{name} is about the first account");
        }
    });
}

/// A WebDAV server whose `zotero` folder is missing until it is created. It accepts ada / s3cret,
/// and shuts down cleanly when dropped.
struct WebDavServer {
    address: String,
    seen: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    server: Arc<tiny_http::Server>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for WebDavServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn start_webdav() -> WebDavServer {
    /// ada:s3cret
    const ADA: &str = "Basic YWRhOnMzY3JldA==";

    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind loopback server"));
    let port = server.server_addr().to_ip().expect("ip address").port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_loop = Arc::clone(&stop);
    let server_loop = Arc::clone(&server);
    let thread = thread::spawn(move || {
        let mut folder = false;
        let mut files = std::collections::BTreeMap::new();
        while !stop_loop.load(Ordering::SeqCst) {
            let Ok(mut request) = server_loop.recv() else {
                break;
            };
            if stop_loop.load(Ordering::SeqCst) {
                break;
            }
            let method = request.method().to_string();
            let url = request.url().to_owned();
            log.lock().unwrap().push(format!("{method} {url}"));
            let login = request.headers().iter().find(|h| h.field.equiv("Authorization"));
            let (status, body) = if login.map(|h| h.value.as_str()) != Some(ADA) {
                (401, String::new())
            } else {
                match method.as_str() {
                    "PROPFIND" if url == "/dav/" || (folder && url == "/dav/zotero/") => {
                        (207, "<multistatus xmlns='DAV:'/>".to_owned())
                    }
                    "MKCOL" if url == "/dav/zotero/" => {
                        folder = true;
                        (201, String::new())
                    }
                    "PUT" if folder => {
                        let mut body = String::new();
                        request.as_reader().read_to_string(&mut body).expect("body");
                        files.insert(url, body);
                        (201, String::new())
                    }
                    "GET" if files.contains_key(&url) => (200, files[&url].clone()),
                    "DELETE" if files.remove(&url).is_some() => (204, String::new()),
                    _ => (404, String::new()),
                }
            };
            let _ = request.respond(tiny_http::Response::from_string(body).with_status_code(status));
        }
    });
    WebDavServer {
        address: format!("http://127.0.0.1:{port}/dav"),
        seen,
        stop,
        server,
        thread: Some(thread),
    }
}

fn webdav_check(cx: &mut TestAppContext, state: &Entity<AppState>) -> WebDavCheck {
    for _ in 0..300 {
        cx.run_until_parked();
        let check = cx.read(|cx| state.read(cx).zotero_sync_account().webdav_check);
        if check != WebDavCheck::Checking {
            return check;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the WebDAV check did not finish");
}

/// The server is saved and really checked, its folder can be created, the password goes to its own
/// store and never to the settings file, and a sync uses all of it only while WebDAV is chosen.
#[gpui::test]
fn webdav_server_is_checked_saved_and_used(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-webdav").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let server = KeysServer::start(Vec::new());
    let state = open_state(cx, &fixture, &Arc::default(), &server);
    let passwords = Arc::new(MemoryZoteroKeyStore::new(None));
    state.update(cx, |st, _| st.set_webdav_password_store(passwords.clone()));
    let webdav = start_webdav();
    let (address, seen) = (webdav.address.clone(), Arc::clone(&webdav.seen));
    let save = |cx: &mut TestAppContext, address: &str, user: &str, password: &str| {
        state.update(cx, |st, cx| st.save_webdav_server(address, user, password, cx));
        webdav_check(cx, &state)
    };
    let failed = |check| match check {
        WebDavCheck::Failed(message) => message,
        other => panic!("expected a failure, got {other:?}"),
    };

    // Nothing is sent before everything is filled in.
    assert!(failed(save(cx, "", "ada", "x")).contains("address"));
    assert!(failed(save(cx, &address, " ", "x")).contains("user name"));
    assert!(failed(save(cx, &address, "ada", "")).contains("password"));
    assert!(seen.lock().unwrap().is_empty());

    assert!(failed(save(cx, &address, "ada", "wrong")).contains("user name or password"));
    let missing = save(cx, &address, "ada", "s3cret");
    assert_eq!(missing, WebDavCheck::FolderMissing(format!("{address}/zotero/")));
    state.update(cx, |st, cx| st.create_webdav_folder(cx));
    assert_eq!(webdav_check(cx, &state), WebDavCheck::Works);

    // The saved password is used again for the same server, and for no other server or user.
    let is_saved = |cx: &mut TestAppContext, address: &str, user: &str| {
        cx.read(|cx| state.read(cx).is_saved_webdav_server(address, user))
    };
    assert!(is_saved(cx, &format!("{address}/"), " ada "));
    assert!(!is_saved(cx, &address, "eve"));
    assert!(!is_saved(cx, "https://other.invalid/dav", "ada"));
    assert!(!is_saved(cx, "", ""));
    assert_eq!(save(cx, &format!("{address}/"), "ada", ""), WebDavCheck::Works);
    let requests = seen.lock().unwrap().len();
    assert!(failed(save(cx, &address, "eve", "")).contains("password"));
    assert!(failed(save(cx, "https://other.invalid/dav", "ada", "")).contains("password"));
    assert_eq!(seen.lock().unwrap().len(), requests);

    // zotero.org stays the storage until WebDAV is chosen.
    let config = |cx: &mut TestAppContext| cx.read(|cx| state.read(cx).web_sync_config("key"));
    assert_eq!(config(cx).webdav_url, None);
    assert_eq!(config(cx).webdav_pass, None);
    state.update(cx, |st, cx| st.set_zotero_sync_file_storage(SyncFileStorage::WebDav, cx));
    let used = config(cx);
    assert_eq!(used.webdav_url, Some(format!("{address}/")));
    assert_eq!(used.webdav_user.as_deref(), Some("ada"));
    assert_eq!(used.webdav_pass.as_deref(), Some("s3cret"));

    assert_eq!(passwords.value().as_deref(), Some("s3cret"));
    let saved = saved_account(&fixture);
    assert!(saved.contains("webdav") && !saved.contains("s3cret"), "{saved}");

    // A restart keeps the choice and the server.
    let again = open_state(cx, &fixture, &Arc::default(), &server);
    let settings = cx.read(|cx| again.read(cx).zotero_sync_account().settings);
    assert_eq!(settings.file_storage, SyncFileStorage::WebDav);
    assert_eq!(settings.webdav_url, format!("{address}/"));

    // Removing the server forgets the password too, and does not fall back to zotero.org.
    state.update(cx, |st, cx| st.remove_webdav_server(cx));
    assert_eq!(passwords.value(), None);
    assert!(!saved_account(&fixture).contains(&address));
    assert!(!is_saved(cx, &address, "ada"));
    assert_eq!(webdav_check(cx, &state), WebDavCheck::NotChecked);
    assert_eq!(config(cx).webdav_url.as_deref(), Some(""));
}

/// Settings > Sync: a WebDAV server is chosen with a click, filled in with the keyboard alone, and
/// its folder is created and the server removed with clicks.
#[gpui::test]
fn a_webdav_server_is_set_up_with_clicks_and_keys(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-webdav-settings").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let webdav = start_webdav();
    let (address, seen) = (webdav.address.clone(), Arc::clone(&webdav.seen));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open the throwaway library");
    // The password is kept in memory: the real system keychain is never read or written.
    let passwords = Arc::new(MemoryZoteroKeyStore::new(None));
    app.set_webdav_password_store(passwords.clone());
    app.suppress_startup_connector_prompt();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let shown = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ZincApp::new(shown, cx));
    cx.simulate_resize(size(px(1400.), px(1000.)));
    state.update(cx, |st, cx| {
        st.open_settings(Some("sync"), cx);
    });
    let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
        cx.run_until_parked();
        let shown = |cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not shown"))
        };
        // Scroll the row into the middle of the window, as a person would.
        let middle = gpui::point(px(700.), px(500.));
        let away = middle.y - shown(cx).center().y;
        cx.simulate_event(gpui::ScrollEvent {
            position: middle,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), away)),
            ..Default::default()
        });
        cx.run_until_parked();
        let button = shown(cx);
        assert!(button.top() > px(0.) && button.bottom() < px(1000.), "{selector} is out of view");
        cx.simulate_click(button.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    };
    let settings = |cx: &mut gpui::VisualTestContext| {
        cx.read(|cx| state.read(cx).zotero_sync_account().settings)
    };

    // The fields belong to WebDAV and are hidden while the files are kept on zotero.org.
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-sync-webdav-save").is_none());
    click(cx, "settings-sync-file-storage-1");
    assert_eq!(settings(cx).file_storage, SyncFileStorage::WebDav);
    assert!(cx.debug_bounds("settings-sync-webdav-remove").is_none(), "there is no server yet");

    // Tab goes from the choice through the three fields to the button, and Enter presses it.
    for text in [address.as_str(), "ada", "s3cret"] {
        cx.simulate_keystrokes("tab");
        cx.simulate_input(text);
    }
    assert!(seen.lock().unwrap().is_empty(), "typing sends nothing");
    cx.simulate_keystrokes("tab enter");
    // A button is pressed when the key goes up again.
    cx.simulate_event(gpui::KeyUpEvent { keystroke: gpui::Keystroke::parse("enter").unwrap() });
    assert_eq!(webdav_check(cx, &state), WebDavCheck::FolderMissing(format!("{address}/zotero/")));
    assert_eq!(settings(cx).webdav_url, address);
    assert_eq!(settings(cx).webdav_user, "ada");
    assert_eq!(passwords.value().as_deref(), Some("s3cret"));

    click(cx, "settings-sync-webdav-create");
    assert_eq!(webdav_check(cx, &state), WebDavCheck::Works);
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-sync-webdav-create").is_none(), "the folder exists now");

    // The password field was emptied, and the saved password is used for the same server.
    click(cx, "settings-sync-webdav-save");
    assert_eq!(webdav_check(cx, &state), WebDavCheck::Works);

    click(cx, "settings-sync-webdav-remove");
    assert_eq!(passwords.value(), None);
    assert_eq!(settings(cx).webdav_url, "");
    assert_eq!(settings(cx).file_storage, SyncFileStorage::WebDav);
    assert!(cx.debug_bounds("settings-sync-webdav-remove").is_none());
    // The fields are empty too: nothing is left to send.
    let requests = seen.lock().unwrap().len();
    click(cx, "settings-sync-webdav-save");
    assert!(matches!(webdav_check(cx, &state), WebDavCheck::Failed(why) if why.contains("address")));
    assert_eq!(seen.lock().unwrap().len(), requests);
}

/// Stands in for zotero.org and holds back every answer from the items on until the test allows it.
struct GatedZotero {
    /// 0: hold the items back, 1: hold the file back, 2: answer everything.
    stage: AtomicUsize,
}

impl GatedZotero {
    fn wait_for(&self, stage: usize) {
        // Bounded: the sync thread always ends, even when the test fails.
        for _ in 0..3_000 {
            if self.stage.load(Ordering::SeqCst) >= stage {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl HttpBackend for GatedZotero {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let (status, body) = if req.url.ends_with("/keys/current") {
            (200, key_of(42, false, true, None))
        } else if req.url.contains("/file") {
            self.wait_for(2);
            (404, json!({}))
        } else if req.url.contains("/collections") {
            (200, json!({}))
        } else if req.url.contains("format=versions") {
            (200, json!({ "PAPER234": 1, "FILE2345": 2 }))
        } else if req.url.contains("itemKey=") {
            self.wait_for(1);
            let paper = json!({ "key": "PAPER234", "version": 1,
                "itemType": "journalArticle", "title": "Arrived" });
            let file = json!({ "key": "FILE2345", "version": 2, "itemType": "attachment",
                "parentItem": "PAPER234", "linkMode": "imported_file", "title": "PDF",
                "filename": "paper.pdf", "contentType": "application/pdf",
                "md5": "0123456789abcdef0123456789abcdef", "mtime": 1_700_000_000_000_i64 });
            (200, json!([
                { "key": "PAPER234", "version": 1, "data": paper },
                { "key": "FILE2345", "version": 2, "data": file },
            ]))
        } else {
            (404, json!({}))
        };
        Ok(HttpResponse {
            status,
            headers: [("Last-Modified-Version".to_owned(), "2".to_owned())].into(),
            body: body.to_string().into_bytes(),
        })
    }
}

/// [`GatedZotero`], which also holds back the list of items until `open`.
struct HeldList {
    zotero: GatedZotero,
    open: AtomicBool,
}

impl HttpBackend for HeldList {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        // Bounded, as in `GatedZotero::wait_for`.
        for _ in 0..3_000 {
            if self.open.load(Ordering::SeqCst) || !req.url.contains("format=versions") {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        self.zotero.send(req)
    }
}

/// Let the sync thread and the app work until `ready`.
fn wait_for_sync(
    cx: &mut TestAppContext,
    state: &Entity<AppState>,
    what: &str,
    ready: impl Fn(&AppState) -> bool,
) {
    for _ in 0..500 {
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        if cx.read(|cx| ready(state.read(cx))) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let label = cx.read(|cx| state.read(cx).web_sync.progress().map(|p| p.label.clone()));
    panic!("{what} did not happen; the sync says {label:?}");
}

/// A stopped first sync no longer promises that the items appear.
#[gpui::test]
fn a_stopped_first_sync_shows_an_empty_list(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-first-stopped").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(GatedZotero { stage: AtomicUsize::new(0) });
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open the throwaway library");
    app.web_sync.http_hook = Some(zotero.clone());
    let state = cx.update(|cx| cx.new(|_| app));
    let config = ZoteroSyncConfig { api_key: "test-key".to_owned(), ..Default::default() };
    assert!(state.update(cx, |st, cx| st.start_web_sync(config, cx)));
    wait_for_sync(cx, &state, "the first message", |st| {
        st.web_sync.first_items_message().is_some()
    });

    state.update(cx, |st, cx| st.cancel_web_sync(cx));
    assert_eq!(cx.read(|cx| state.read(cx).web_sync.first_items_message()), None);
    zotero.stage.store(2, Ordering::SeqCst);
    wait_for_sync(cx, &state, "the end of the sync", |st| !st.web_sync.is_running());
}

/// A search without results in a library with items is not a first sync.
#[gpui::test]
fn a_library_with_items_never_shows_the_first_sync_message(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("sync-not-first").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(GatedZotero { stage: AtomicUsize::new(0) });
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open the throwaway library");
    app.web_sync.http_hook = Some(zotero.clone());
    app.items.clear();
    app.collections.clear();
    let state = cx.update(|cx| cx.new(|_| app));
    let config =
        ZoteroSyncConfig { api_key: "test-key".to_owned(), push: false, ..Default::default() };
    assert!(state.update(cx, |st, cx| st.start_web_sync(config, cx)));
    wait_for_sync(cx, &state, "receiving", |st| {
        st.web_sync.progress().is_some_and(|p| p.phase == zn_ui_state::WebSyncPhase::Receiving)
    });
    assert_eq!(cx.read(|cx| state.read(cx).web_sync.first_items_message()), None);
    zotero.stage.store(2, Ordering::SeqCst);
    wait_for_sync(cx, &state, "the end of the sync", |st| !st.web_sync.is_running());
}

/// The first sync says how far it is, and shows the items while the files are still on their way.
#[gpui::test]
fn first_sync_shows_its_progress_and_the_items_before_the_files(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-first-progress").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(GatedZotero { stage: AtomicUsize::new(0) });
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open the throwaway library");
    app.web_sync.http_hook = Some(zotero.clone());
    app.suppress_startup_connector_prompt();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let shown = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ZincApp::new(shown, cx));
    cx.simulate_resize(size(px(1400.), px(900.)));

    let config = ZoteroSyncConfig {
        api_key: "test-key".to_owned(),
        files: SyncFilesMode::Download.into(),
        ..Default::default()
    };
    assert!(state.update(cx, |st, cx| st.start_web_sync(config, cx)));

    wait_for_sync(cx, &state, "the item count", |st| {
        st.web_sync.first_items_message().is_some_and(|message| {
            message.starts_with("Getting your library from Zotero: 0 of 2. Your items appear here")
        })
    });
    assert!(cx.read(|cx| state.read(cx).items.is_empty()));
    cx.run_until_parked();
    let message = cx.read(|cx| state.read(cx).web_sync.first_items_message()).unwrap();
    let drawn: &'static str = format!("empty-list: {message}").leak();
    assert!(cx.debug_bounds(drawn).is_some(), "the list does not show {message:?}");
    assert!(cx.debug_bounds("status-sync: zotero.org: Syncing… 0%").is_some());

    zotero.stage.store(1, Ordering::SeqCst);
    wait_for_sync(cx, &state, "showing the items before the files", |st| {
        st.items.len() == 1
            && st.web_sync.progress().is_some_and(|p| {
                p.label == "Downloading attachment files: 0 of 1" && p.percent == Some(0)
            })
    });
    assert!(cx.read(|cx| {
        let st = state.read(cx);
        st.web_sync.is_running() && st.web_sync.first_items_message().is_none()
    }));

    zotero.stage.store(2, Ordering::SeqCst);
    wait_for_sync(cx, &state, "the end of the sync", |st| !st.web_sync.is_running());
    assert_eq!(cx.read(|cx| state.read(cx).items.len()), 1);
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-sync-pill").is_none(), "the status bar still shows the sync");
}

/// A change made just before quitting is sent before Zinc ends. Without one, or without a network, quitting does not wait.
#[gpui::test]
fn the_last_changes_are_sent_before_zinc_quits(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("sync-quit").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(CalmZotero::default());
    let state = linked_library(cx, &fixture, &zotero);
    sync_now(cx, &state);
    pass(cx, &state, 10);
    zotero.sent();
    let quits = |cx: &mut TestAppContext, tried: &mut i64| {
        let waits = state.update(cx, |st, cx| st.should_sync_before_quit() && st.sync_before_quit(tried, cx));
        wait_for_sync(cx, &state, "the end of the sync", |st| !st.web_sync.is_running());
        !waits
    };
    assert!(quits(cx, &mut 0), "nothing to send");

    retitle(cx, &state, "Last words");
    for automatically in [false, true] {
        state.update(cx, |st, cx| {
            st.set_zotero_sync_automatically(automatically, cx);
            assert_eq!(st.should_sync_before_quit(), automatically);
        });
    }
    let mut tried = 0;
    assert!(!quits(cx, &mut tried));
    assert!(zotero.sent().contains("Last words"));
    assert!(quits(cx, &mut tried), "everything is sent");

    zotero.offline.store(true, Ordering::SeqCst);
    retitle(cx, &state, "No network");
    assert!(!quits(cx, &mut 0));
    assert!(quits(cx, &mut 0), "it does not try again after a failure");
    zotero.offline.store(false, Ordering::SeqCst);
    sync_now(cx, &state);
    assert!(zotero.sent().contains("No network"), "the change is not lost");
}

/// Quit closes the window first and sends the change afterwards. Opening Zinc again meanwhile keeps it open.
#[gpui::test]
fn the_window_closes_before_the_last_changes_are_sent(cx: &mut TestAppContext) {
    use zn_gpui_app::last_sync::{LastSync, is_waiting, quit};

    let fixture = TempLibraryFixture::seeded("sync-quit-window").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(CalmZotero::default());
    let state = linked_library(cx, &fixture, &zotero);
    sync_now(cx, &state);
    zotero.sent();
    retitle(cx, &state, "Last words");
    cx.update(|cx| {
        cx.set_global(state.read(cx).build_theme_tokens());
        cx.set_global(LastSync::new(state.clone(), Arc::default()));
    });
    for opened_again in [true, false] {
        let shown = state.clone();
        cx.add_window(move |_, cx| ZincApp::new(shown, cx));
        cx.run_until_parked();
        cx.update(quit);
        assert!(cx.windows().is_empty() && cx.read(is_waiting));
        assert_eq!(zotero.sent(), "", "the window closes first");
        if opened_again {
            let shown = state.clone();
            let window = cx.add_window(move |_, cx| ZincApp::new(shown, cx));
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            assert!(!cx.read(is_waiting) && cx.windows().len() == 1);
            window.update(cx, |_, window, _| window.remove_window()).unwrap();
        }
    }
    wait_for_sync(cx, &state, "the last change", |_| zotero.sent.lock().unwrap().concat().contains("Last words"));
}

/// The window shows a conflict itself when the person opens Zinc again during the sync before quitting.
#[gpui::test]
fn a_conflict_is_not_shown_again_when_zinc_stays_open(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("sync-quit-stays").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = linked_library(cx, &fixture, &Arc::default());
    sync_now(cx, &state);
    retitle(cx, &state, "Mine");
    state.update(cx, |st, cx| {
        assert!(st.sync_before_quit(&mut 0, cx));
        let noted = st.show_conflicts_at_next_start();
        st.stays_after_all(noted);
    });
    wait_for_sync(cx, &state, "the end of the sync", |st| !st.web_sync.is_running());
    state.update(cx, |st, _| {
        let sql = "INSERT INTO sync_conflicts(type, key, local, remote, resolved)
                   SELECT 'item', min(key), '{\"title\": \"Mine\"}', '{\"title\": \"Theirs\"}', 'remote' FROM items";
        st.db().execute(sql, &[]).unwrap();
        st.toasts.clear();
    });
    pass(cx, &state, 5);
    assert!(cx.read(|cx| state.read(cx).sync_conflicts.is_empty()));
}

/// A conflict in the sync before quitting is shown after the next start: nobody was there to see it.
#[gpui::test]
fn a_conflict_found_while_quitting_is_shown_at_the_next_start(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("sync-quit-conflict").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (zotero, store) = (Arc::new(CalmZotero::default()), Arc::default());
    // As a sync records a conflict.
    let conflict = |state: &Entity<AppState>, cx: &mut TestAppContext, theirs: &str| {
        let sql = format!(
            r#"INSERT INTO sync_conflicts(type, key, local, remote, resolved)
               SELECT 'item', min(key), '{{"title": "Mine"}}', '{{"title": "{theirs}"}}', 'remote' FROM items
               WHERE item_type = 'journalArticle'"#
        );
        state.update(cx, |st, _| st.db().execute(&sql, &[]).unwrap());
    };
    let state = linked_library_with(cx, &fixture, &zotero, &store);
    sync_now(cx, &state);
    conflict(&state, cx, "Seen before");
    pass(cx, &state, 10);
    retitle(cx, &state, "Mine");
    assert!(state.update(cx, |st, cx| st.sync_before_quit(&mut 0, cx)));
    conflict(&state, cx, "Theirs");
    state.update(cx, |st, _| st.show_conflicts_at_next_start());
    wait_for_sync(cx, &state, "the end of the sync", |st| !st.web_sync.is_running());
    drop(state);

    for starts in 0..2 {
        let state = open_state(cx, &fixture, &store, &KeysServer::start(Vec::new()));
        state.update(cx, |st, cx| {
            st.web_sync.http_hook = Some(zotero.clone());
            st.poll_automatic_sync(cx);
            let shown: Vec<_> = st.sync_conflicts.iter().map(|c| c.diff_summary.clone()).collect();
            let says = st.toasts.iter().any(|t| format!("{:?}", t.description).contains("1 conflict needs your review"));
            if starts == 0 {
                assert!(shown.len() == 1 && shown[0].contains("Theirs"), "{shown:?}");
                assert!(says);
            } else {
                assert!(shown.is_empty() && !says, "shown once");
            }
        });
    }
}

/// The status bar shows how much of the current step is done, and a click on it opens the details.
#[gpui::test]
fn the_status_bar_shows_the_percentage_and_opens_the_details(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-status-bar").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open the throwaway library");
    let zotero = Arc::new(HeldList {
        zotero: GatedZotero { stage: AtomicUsize::new(0) },
        open: AtomicBool::new(false),
    });
    app.web_sync.http_hook = Some(zotero.clone());
    app.suppress_startup_connector_prompt();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let shown = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ZincApp::new(shown, cx));
    cx.simulate_resize(size(px(1400.), px(900.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-sync-pill").is_none(), "nothing syncs yet");

    let config = ZoteroSyncConfig { api_key: "test-key".to_owned(), ..Default::default() };
    assert!(state.update(cx, |st, cx| st.start_web_sync(config, cx)));
    // Before the number of items is known there is no percentage.
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-sync: zotero.org: Syncing…").is_some());
    zotero.open.store(true, Ordering::SeqCst);
    wait_for_sync(cx, &state, "the item count", |st| {
        st.web_sync.progress().is_some_and(|p| p.percent == Some(0))
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-sync: zotero.org: Syncing… 0%").is_some());
    assert!(cx.debug_bounds("status-sync: zotero.org: Syncing…").is_none());

    let pill = cx.debug_bounds("status-sync-pill").expect("the sync in the status bar");
    cx.simulate_click(pill.center(), gpui::Modifiers::default());
    assert!(cx.read(|cx| {
        matches!(state.read(cx).open_dialog, Some(ActiveDialog::SyncStatus))
    }));

    // A narrow window has no room for the text, and keeps the symbol.
    cx.simulate_resize(size(px(480.), px(900.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-sync-pill").is_some());
    assert!(cx.debug_bounds("status-sync: zotero.org: Syncing… 0%").is_none());

    zotero.zotero.stage.store(2, Ordering::SeqCst);
    wait_for_sync(cx, &state, "the end of the sync", |st| !st.web_sync.is_running());
}

/// Both syncs at a time: each has its own place in the status bar, and it is gone afterwards.
#[gpui::test]
fn the_status_bar_names_each_sync_while_it_works(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-status-both").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let folder = crate::zotero_local_sync::ZoteroDir::new("status-both");
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open the throwaway library");
    let zotero = Arc::new(HeldList {
        zotero: GatedZotero { stage: AtomicUsize::new(2) },
        open: AtomicBool::new(false),
    });
    app.web_sync.http_hook = Some(zotero.clone());
    app.suppress_startup_connector_prompt();
    app.set_zotero_running_probe(|| false);
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let shown = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ZincApp::new(shown, cx));
    cx.simulate_resize(size(px(1400.), px(900.)));

    state.update(cx, |st, cx| {
        st.zotero_local_use_folder(Some(folder.path()), cx);
        st.set_zotero_local_sync(true, cx);
    });
    let local_rests = |cx: &mut gpui::VisualTestContext, what: &str| {
        for _ in 0..1_000 {
            state.update(cx, |st, cx| st.poll_zotero_local_sync(cx));
            let status = cx.read(|cx| state.read(cx).zotero_local_view().status);
            if status.last_read_at.is_some() && !status.busy {
                assert_eq!(status.last_error, None);
                cx.run_until_parked();
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("{what} did not end");
    };
    local_rests(cx, "the first read");
    assert!(cx.debug_bounds("status-sync-local-pill").is_none(), "nothing to do");
    assert!(cx.debug_bounds("status-sync-pill").is_none());

    // zotero.org has the turn, so the other one waits for it and both are at work.
    let config = ZoteroSyncConfig { api_key: "test-key".to_owned(), ..Default::default() };
    assert!(state.update(cx, |st, cx| st.start_web_sync(config, cx)));
    wait_for_sync(cx, &state, "the turn of zotero.org", |st| {
        st.web_sync.progress().is_some_and(|p| p.phase != zn_ui_state::WebSyncPhase::Starting)
    });
    assert!(cx.debug_bounds("status-sync-local-pill").is_none());
    assert!(state.update(cx, |st, cx| st.zotero_local_sync_now(cx)));
    for _ in 0..500 {
        state.update(cx, |st, cx| st.poll_zotero_local_sync(cx));
        if cx.read(|cx| state.read(cx).zotero_local_view().status.busy) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-sync: zotero.org: Syncing…").is_some());
    assert!(cx.debug_bounds("status-sync: Local Zotero: Syncing…").is_some());

    zotero.open.store(true, Ordering::SeqCst);
    wait_for_sync(cx, &state, "the end of the sync", |st| !st.web_sync.is_running());
    local_rests(cx, "the second read");
    assert!(cx.debug_bounds("status-sync-pill").is_none());
    assert!(cx.debug_bounds("status-sync-local-pill").is_none());
}

/// Stands in for zotero.org with an account that has nothing new, and accepts every change.
#[derive(Default)]
struct CalmZotero {
    offline: AtomicBool,
    /// Seconds to ask for in the `Backoff` header of the last answer.
    backoff: AtomicUsize,
    /// Every sync starts with one look at the key.
    syncs: AtomicUsize,
    version: AtomicUsize,
    sent: Mutex<Vec<String>>,
}

impl CalmZotero {
    fn syncs(&self) -> usize {
        self.syncs.load(Ordering::SeqCst)
    }

    fn sent(&self) -> String {
        std::mem::take(&mut *self.sent.lock().unwrap()).concat()
    }
}

impl HttpBackend for CalmZotero {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let key_check = req.url.ends_with("/keys/current");
        let sends = req.method == "POST";
        let lists_groups = req.url.contains("/groups?");
        if key_check {
            self.syncs.fetch_add(1, Ordering::SeqCst);
        }
        if self.offline.load(Ordering::SeqCst) {
            return Err(zn_base::error::CoreError::Io("dns error".to_owned()));
        }
        let body = if key_check {
            key_of(42, true, false, None)
        } else if sends {
            self.version.fetch_add(1, Ordering::SeqCst);
            let body = req.body.unwrap_or_default();
            self.sent.lock().unwrap().push(String::from_utf8_lossy(&body).into_owned());
            let written: Vec<Value> = serde_json::from_slice(&body).unwrap_or_default();
            let version = self.version.load(Ordering::SeqCst);
            let successful: serde_json::Map<String, Value> = written
                .iter()
                .enumerate()
                .map(|(i, object)| {
                    let object = json!({ "key": object["key"], "version": version, "data": object });
                    (i.to_string(), object)
                })
                .collect();
            json!({ "successful": successful, "unchanged": {}, "failed": {} })
        } else {
            json!({})
        };
        let version = self.version.load(Ordering::SeqCst).to_string();
        let mut headers = std::collections::BTreeMap::from([("Last-Modified-Version".to_owned(), version)]);
        let backoff = self.backoff.load(Ordering::SeqCst);
        // The list of groups is the last request of a sync here. A later one would wait in real time.
        if backoff > 0 && lists_groups {
            headers.insert("Backoff".to_owned(), backoff.to_string());
        }
        Ok(HttpResponse { status: 200, headers, body: body.to_string().into_bytes() })
    }
}

/// Let `seconds` pass in the main window, which looks for a due sync all the time. Nothing that
/// happens meanwhile may show a message.
fn pass(cx: &mut TestAppContext, state: &Entity<AppState>, seconds: u64) {
    for _ in 0..seconds {
        cx.executor().advance_clock(Duration::from_secs(1));
        state.update(cx, |st, cx| st.poll_automatic_sync(cx));
        cx.run_until_parked();
        if cx.read(|cx| state.read(cx).web_sync.is_running()) {
            wait_for_sync(cx, state, "the end of the sync", |st| !st.web_sync.is_running());
        }
        let shown = cx.read(|cx| state.read(cx).toasts.iter().map(|t| t.title.to_string()).collect::<Vec<_>>());
        assert!(shown.is_empty(), "an automatic sync shows messages: {shown:?}");
    }
}

fn sync_now(cx: &mut TestAppContext, state: &Entity<AppState>) {
    state.update(cx, |st, cx| st.run_menu_action(MenuAction::SyncNow, cx));
    wait_for_sync(cx, state, "the end of the sync", |st| !st.web_sync.is_running());
    state.update(cx, |st, _| {
        assert!(st.toasts.iter().any(|t| t.title.to_string() == "Library synced"));
        st.toasts.clear();
    });
}

fn retitle(cx: &mut TestAppContext, state: &Entity<AppState>, title: &str) {
    state.update(cx, |st, _| {
        let sql = format!(
            "UPDATE items SET data = json_set(data, '$.title', '{title}')
             WHERE key = (SELECT min(key) FROM items WHERE item_type = 'journalArticle')"
        );
        assert_eq!(st.db().execute(&sql, &[]).expect("change a title"), 1);
    });
}

/// A library linked to account 42, whose syncs go to `zotero`.
fn linked_library(
    cx: &mut TestAppContext,
    fixture: &TempLibraryFixture,
    zotero: &Arc<CalmZotero>,
) -> Entity<AppState> {
    linked_library_with(cx, fixture, zotero, &Arc::default())
}

/// [`linked_library`], with its key in `store`.
fn linked_library_with(
    cx: &mut TestAppContext,
    fixture: &TempLibraryFixture,
    zotero: &Arc<CalmZotero>,
    store: &Arc<MemoryZoteroKeyStore>,
) -> Entity<AppState> {
    let server = KeysServer::start(vec![(200, key_of(42, true, false, None))]);
    let state = open_state(cx, fixture, store, &server);
    state.update(cx, |st, _| st.web_sync.http_hook = Some(zotero.clone()));
    connect(cx, &state, "test-key", false);
    state.update(cx, |st, _| {
        st.toasts.clear();
        st.db().execute("INSERT INTO sync_state(name, value) VALUES('first_sync_accepted:zotero_org', '1')", &[]).unwrap();
    });
    state
}

/// A library's first sync says what it can do and asks for a backup. Until the person agrees nothing
/// is sent, and a library that an older Zinc synced does not go on by itself either.
#[gpui::test]
fn the_first_sync_warns_and_asks_for_a_backup(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("sync-first-warning").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(CalmZotero::default());
    let state = linked_library(cx, &fixture, &zotero);
    sync_now(cx, &state);
    state.update(cx, |st, _| {
        st.db().execute("DELETE FROM sync_state WHERE name LIKE 'first_sync_accepted%'", &[]).unwrap();
    });
    retitle(cx, &state, "Waiting");
    let before = zotero.syncs();
    pass(cx, &state, 400);
    assert_eq!(zotero.syncs(), before, "no automatic sync before the warning");

    state.update(cx, |st, cx| {
        st.run_menu_action(MenuAction::SyncNow, cx);
        assert!(matches!(st.open_dialog, Some(ActiveDialog::ConfirmFirstSync(SyncPartner::ZoteroOrg))));
        assert!(!st.web_sync.is_running());
        let says = st.first_sync_warning(SyncPartner::ZoteroOrg);
        assert!(says.contains("Make a backup first") && says.contains("1 change made in Zinc is waiting"), "{says}");
        st.open_dialog = None;
    });
    pass(cx, &state, 400);
    assert_eq!(zotero.syncs(), before, "Cancel sends nothing");

    state.update(cx, |st, cx| st.accept_first_sync(SyncPartner::ZoteroOrg, cx));
    wait_for_sync(cx, &state, "the end of the sync", |st| !st.web_sync.is_running());
    assert_eq!(zotero.syncs(), before + 1);
    assert!(zotero.sent().contains("Waiting"));
    state.update(cx, |st, _| st.toasts.clear());
    sync_now(cx, &state);
    assert!(cx.read(|cx| state.read(cx).open_dialog.is_none()), "asked once");
}

/// After the first sync by hand, Zinc syncs every few minutes and after a change, without messages.
#[gpui::test]
fn a_library_that_was_synced_once_goes_on_by_itself(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("sync-automatic").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(CalmZotero::default());
    let state = linked_library(cx, &fixture, &zotero);

    pass(cx, &state, 400);
    assert_eq!(zotero.syncs(), 0, "the first sync is started by hand");
    sync_now(cx, &state);
    assert_eq!(zotero.syncs(), 1);
    assert!(!zotero.sent().is_empty());

    pass(cx, &state, 280);
    assert_eq!(zotero.syncs(), 1);
    pass(cx, &state, 30);
    assert_eq!(zotero.syncs(), 2, "five minutes later");
    assert_eq!(zotero.sent(), "", "nothing changed");

    // Changes in a row are sent together, once they stop.
    for title in ["First", "Second", "Third"] {
        retitle(cx, &state, title);
        pass(cx, &state, 6);
    }
    assert_eq!(zotero.syncs(), 2);
    pass(cx, &state, 10);
    assert_eq!(zotero.syncs(), 3);
    assert!(zotero.sent().contains("Third"));
    pass(cx, &state, 60);
    assert_eq!(zotero.syncs(), 3, "a change is sent once");

    // A change stays here while sending is off.
    state.update(cx, |st, cx| st.set_zotero_sync_push(false, cx));
    retitle(cx, &state, "Private");
    pass(cx, &state, 60);
    assert_eq!(zotero.syncs(), 3);

    state.update(cx, |st, cx| st.set_zotero_sync_automatically(false, cx));
    pass(cx, &state, 700);
    assert_eq!(zotero.syncs(), 3, "turned off");
    state.update(cx, |st, cx| st.set_zotero_sync_automatically(true, cx));
    pass(cx, &state, 10);
    assert_eq!(zotero.syncs(), 4, "turned on again");
}

/// Zinc syncs when it starts, but only a library that already belongs to the account.
#[gpui::test]
fn zinc_syncs_at_the_start_but_never_an_unrelated_library(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("sync-automatic-start").expect("fixture");
    let other = TempLibraryFixture::seeded("sync-automatic-other").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(CalmZotero::default());
    let state = linked_library(cx, &fixture, &zotero);
    sync_now(cx, &state);
    drop(state);

    let open = |cx: &mut TestAppContext, library: &TempLibraryFixture| {
        let mut app = AppState::open(Some(library.db_path_str().unwrap().to_owned()), false)
            .expect("open the throwaway library");
        app.set_zotero_key_store(Arc::new(MemoryZoteroKeyStore::new(Some("test-key".to_owned()))));
        app.web_sync.http_hook = Some(zotero.clone());
        assert_eq!(app.zotero_sync_account().user_id, 42, "the account is the computer's");
        cx.update(|cx| cx.new(|_| app))
    };
    let again = open(cx, &fixture);
    pass(cx, &again, 4);
    assert_eq!(zotero.syncs(), 1, "the window comes first");
    pass(cx, &again, 5);
    assert_eq!(zotero.syncs(), 2);

    let unrelated = open(cx, &other);
    pass(cx, &unrelated, 700);
    assert_eq!(zotero.syncs(), 2);
}

/// Without a connection the status bar says so, no message appears, and the tries get rarer.
#[gpui::test]
fn no_connection_is_shown_quietly_and_tried_less_and_less(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("sync-automatic-offline").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(CalmZotero::default());
    let state = linked_library(cx, &fixture, &zotero);
    sync_now(cx, &state);
    cx.update(|cx| {
        let tokens = state.read(cx).build_theme_tokens();
        cx.set_global(tokens);
    });
    state.update(cx, |st, _| st.suppress_startup_connector_prompt());
    let app = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ZincApp::new(app, cx));
    cx.simulate_resize(size(px(1400.), px(900.)));

    zotero.offline.store(true, Ordering::SeqCst);
    pass(cx, &state, 310);
    assert_eq!(zotero.syncs(), 2);
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-sync: zotero.org: Offline").is_some());
    assert!(cx.debug_bounds("status-sync: zotero.org: Sync error").is_none());

    // The next tries come after 1, 2 and 4 minutes, and a change does not bring them forward.
    retitle(cx, &state, "Written on a train");
    pass(cx, &state, 40);
    assert_eq!(zotero.syncs(), 2);
    pass(cx, &state, 30);
    assert_eq!(zotero.syncs(), 3);
    pass(cx, &state, 100);
    assert_eq!(zotero.syncs(), 3);
    pass(cx, &state, 30);
    assert_eq!(zotero.syncs(), 4);
    pass(cx, &state, 200);
    assert_eq!(zotero.syncs(), 4);

    zotero.offline.store(false, Ordering::SeqCst);
    pass(cx, &state, 50);
    assert_eq!(zotero.syncs(), 5);
    assert!(zotero.sent().contains("Written on a train"));
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-sync-pill").is_none());
}

/// When zotero.org asks for a pause, the next automatic sync comes after it.
#[gpui::test]
fn a_pause_zotero_asked_for_is_kept_after_the_sync(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("sync-automatic-pause").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(CalmZotero::default());
    let state = linked_library(cx, &fixture, &zotero);
    sync_now(cx, &state);

    zotero.backoff.store(1_200, Ordering::SeqCst);
    retitle(cx, &state, "Sent before the pause");
    pass(cx, &state, 15);
    assert_eq!(zotero.syncs(), 2);
    retitle(cx, &state, "Sent after the pause");
    pass(cx, &state, 1_180);
    assert_eq!(zotero.syncs(), 2);
    zotero.sent();
    pass(cx, &state, 30);
    assert_eq!(zotero.syncs(), 3);
    assert!(zotero.sent().contains("Sent after the pause"));
}

/// A sync that sends an earlier change reloads the library. The text being typed meanwhile stays,
/// and typing goes on in the same place.
#[gpui::test]
fn typing_goes_on_during_an_automatic_sync(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("sync-automatic-typing").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(CalmZotero::default());
    let state = linked_library(cx, &fixture, &zotero);
    sync_now(cx, &state);
    cx.update(|cx| {
        zn_ui_theme::bind_text_input_keys(cx);
        let tokens = state.read(cx).build_theme_tokens();
        cx.set_global(tokens);
    });
    let shown = state.clone();
    let (pane, cx) = cx.add_window_view(move |_, cx| zn_ui_itempane::ItemPaneView::new(shown, cx));
    cx.simulate_resize(size(px(520.), px(900.)));
    assert!(cx.read(|cx| state.read(cx).primary_selected.is_some()));
    retitle(cx, &state, "Changed before");
    pane.update_in(cx, |pane, window, cx| pane.test_begin_field_edit("abstractNote", "", window, cx));
    cx.run_until_parked();

    cx.simulate_input("Half a sen");
    pass(cx, &state, 15);
    assert_eq!(zotero.syncs(), 2);
    assert!(zotero.sent().contains("Changed before"));
    cx.simulate_input("tence");
    assert_eq!(cx.read(|cx| pane.read(cx).test_field_input_text(cx)), "Half a sentence");

    pane.update(cx, |pane, cx| pane.flush_pending_edits(cx));
    pass(cx, &state, 15);
    assert_eq!(zotero.syncs(), 3);
    assert!(zotero.sent().contains("Half a sentence"));
}

/// A first sync that was stopped does not go on by itself.
#[gpui::test]
fn a_stopped_first_sync_does_not_start_again(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("sync-automatic-stopped").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let calm = Arc::new(CalmZotero::default());
    let state = linked_library(cx, &fixture, &calm);
    let held = Arc::new(HeldList {
        zotero: GatedZotero { stage: AtomicUsize::new(2) },
        open: AtomicBool::new(false),
    });
    state.update(cx, |st, cx| {
        st.web_sync.http_hook = Some(held.clone());
        st.run_menu_action(MenuAction::SyncNow, cx);
    });
    wait_for_sync(cx, &state, "receiving", |st| st.web_sync.first_items_message().is_some());
    state.update(cx, |st, cx| st.cancel_web_sync(cx));
    held.open.store(true, Ordering::SeqCst);
    wait_for_sync(cx, &state, "the end of the sync", |st| !st.web_sync.is_running());
    state.update(cx, |st, _| {
        st.web_sync.http_hook = Some(calm.clone());
        st.toasts.clear();
    });

    pass(cx, &state, 700);
    assert_eq!(calm.syncs(), 0);
    sync_now(cx, &state);
    pass(cx, &state, 310);
    assert_eq!(calm.syncs(), 2);
}

/// When the key cannot be read, the status bar says so, without a message.
#[gpui::test]
fn an_unreadable_key_is_shown_quietly(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("sync-automatic-no-key").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let zotero = Arc::new(CalmZotero::default());
    let store = Arc::new(MemoryZoteroKeyStore::new(None));
    let state = linked_library_with(cx, &fixture, &zotero, &store);
    sync_now(cx, &state);
    store.delete().unwrap();
    assert!(cx.read(|cx| state.read(cx).zotero_sync_account().key_set));

    pass(cx, &state, 310);
    assert_eq!(zotero.syncs(), 1);
    let status = cx.read(|cx| state.read(cx).sync_status.clone());
    assert!(
        matches!(&status, zn_ui_state::SyncState::Error(why) if why.contains("API key")),
        "{status:?}"
    );

    store.set("test-key").unwrap();
    pass(cx, &state, 70);
    assert_eq!(zotero.syncs(), 2);
}
