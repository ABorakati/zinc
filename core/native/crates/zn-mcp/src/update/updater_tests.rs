//! `Updater` tests ported from `core/test/update/updater.test.ts` and `e2e.test.ts`: the security
//! guards (a forged or tampered update is never offered or run, the installer is checked again
//! right before it runs, install-on-exit runs only after a normal verified exit) and the download
//! rules (resume, reuse, size and hash checks, cleanup).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use serde_json::{json, Value};
use zn_db::files::storage::Sha256;

use super::manifest::{
    generate_test_keypair, sign_manifest_with_seed, ErrorPhase, KeyPair, Manifest,
    UnsignedManifest, UpdateEnv, UpdateError, UpdateErrorCode, UpdateSettings, UpdateState,
    Updater,
};

const DIR: &str = "C:/fake/updates";
const CURRENT: &str = "0.1.0+b7cd9fc4-20261106";
const FEED: &str = "https://example.org/latest.json";

fn sha256_hex(b: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(b);
    h.finalize_hex()
}

/// A signed update: the key pair, the installer bytes and the manifest that describes them.
struct Fx {
    kp: KeyPair,
    bytes: Vec<u8>,
    manifest: Manifest,
}

fn fx_with(version: &str, min_version: Option<&str>, seed: u8) -> Fx {
    let kp = generate_test_keypair([seed; 32]);
    let bytes: Vec<u8> = (0..5000).map(|i| ((i * 7 + 3) % 251) as u8).collect();
    let manifest = sign_manifest_with_seed(
        &UnsignedManifest {
            version: version.into(),
            released_at: "2026-12-01T09:00:00Z".into(),
            notes: "notes".into(),
            url: "https://example.org/zotero-next-setup.exe".into(),
            sha256: sha256_hex(&bytes),
            size: bytes.len() as u64,
            min_version: min_version.map(str::to_owned),
            platform: None,
        },
        &kp.seed,
    )
    .unwrap();
    Fx {
        kp,
        bytes,
        manifest,
    }
}

fn fx() -> Fx {
    fx_with("0.2.0", None, 11)
}

/// The OS side, in memory: files, a feed, a download server and a log of what ran.
struct FakeEnv {
    feed: RefCell<String>,
    served: RefCell<Vec<u8>>,
    files: RefCell<BTreeMap<String, Vec<u8>>>,
    fetch_error: RefCell<Option<UpdateError>>,
    fetch_calls: RefCell<Vec<String>>,
    download_offsets: RefCell<Vec<u64>>,
    fail_download: Cell<bool>,
    fail_installer: Cell<bool>,
    installer_calls: RefCell<Vec<(String, Vec<String>)>>,
    exits: RefCell<Vec<i32>>,
    ops: RefCell<Vec<String>>,
}

impl FakeEnv {
    fn new(fx: &Fx) -> Self {
        Self {
            feed: RefCell::new(serde_json::to_string(&fx.manifest).unwrap()),
            served: RefCell::new(fx.bytes.clone()),
            files: RefCell::new(BTreeMap::new()),
            fetch_error: RefCell::new(None),
            fetch_calls: RefCell::new(Vec::new()),
            download_offsets: RefCell::new(Vec::new()),
            fail_download: Cell::new(false),
            fail_installer: Cell::new(false),
            installer_calls: RefCell::new(Vec::new()),
            exits: RefCell::new(Vec::new()),
            ops: RefCell::new(Vec::new()),
        }
    }

    fn path(name: &str) -> String {
        format!("{DIR}/{name}")
    }

    fn installer_path(version: &str) -> String {
        Self::path(&format!("zotero-next-{version}-setup.exe"))
    }

    fn put(&self, path: &str, bytes: Vec<u8>) {
        self.files.borrow_mut().insert(path.to_owned(), bytes);
    }

    fn has(&self, path: &str) -> bool {
        self.files.borrow().contains_key(path)
    }

    fn feed_json(&self, v: &Value) {
        *self.feed.borrow_mut() = v.to_string();
    }
}

impl UpdateEnv for FakeEnv {
    fn updates_dir(&self) -> &str {
        DIR
    }

    fn pid(&self) -> u32 {
        4242
    }

    fn fetch_text(&self, url: &str, _max_bytes: usize) -> Result<String, UpdateError> {
        self.fetch_calls.borrow_mut().push(url.to_owned());
        if let Some(e) = self.fetch_error.borrow().clone() {
            return Err(e);
        }
        Ok(self.feed.borrow().clone())
    }

    fn download(
        &self,
        _url: &str,
        dest: &str,
        offset: u64,
        _max_bytes: Option<u64>,
        on_progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), UpdateError> {
        self.download_offsets.borrow_mut().push(offset);
        if self.fail_download.get() {
            return Err(UpdateError::new(
                UpdateErrorCode::Network,
                "connection reset",
            ));
        }
        let body = self.served.borrow();
        let off = offset as usize;
        let mut next = if off > 0 {
            self.files.borrow().get(dest).cloned().unwrap_or_default()
        } else {
            Vec::new()
        };
        if off < body.len() {
            next.extend_from_slice(&body[off..]);
        }
        let len = next.len() as u64;
        self.files.borrow_mut().insert(dest.to_owned(), next);
        on_progress(len, body.len() as u64);
        Ok(())
    }

    fn file_size(&self, path: &str) -> Option<u64> {
        self.files.borrow().get(path).map(|v| v.len() as u64)
    }

    fn sha256(&self, path: &str) -> Result<String, UpdateError> {
        let b = self
            .files
            .borrow()
            .get(path)
            .cloned()
            .ok_or_else(|| UpdateError::new(UpdateErrorCode::HashMismatch, "no such file"))?;
        Ok(sha256_hex(&b))
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), UpdateError> {
        let v = self.files.borrow_mut().remove(from).unwrap();
        self.files.borrow_mut().insert(to.to_owned(), v);
        Ok(())
    }

    fn remove(&self, path: &str) -> Result<(), UpdateError> {
        self.files.borrow_mut().remove(path);
        Ok(())
    }

    fn list(&self, dir: &str) -> Vec<String> {
        let prefix = format!("{dir}/");
        self.files
            .borrow()
            .keys()
            .filter_map(|k| k.strip_prefix(&prefix).map(str::to_owned))
            .collect()
    }

    fn run_installer(&self, file: &str, args: &[String]) -> Result<(), UpdateError> {
        if self.fail_installer.get() {
            return Err(UpdateError::new(UpdateErrorCode::Installer, "EACCES"));
        }
        self.ops.borrow_mut().push("installer".to_owned());
        self.installer_calls
            .borrow_mut()
            .push((file.to_owned(), args.to_vec()));
        Ok(())
    }

    fn exit(&self, code: i32) {
        self.ops.borrow_mut().push("exit".to_owned());
        self.exits.borrow_mut().push(code);
    }
}

fn updater<'a>(fx: &Fx, env: &'a FakeEnv, enabled: bool, auto_download: bool) -> Updater<'a> {
    Updater::new(
        CURRENT,
        fx.kp.public_key.clone(),
        move || UpdateSettings {
            enabled,
            auto_download,
            feed_url: FEED.to_owned(),
        },
        env,
    )
}

fn is_error(u: &Updater<'_>, phase: ErrorPhase, code: &str) -> bool {
    matches!(
        &u.model().state,
        UpdateState::Error { phase: p, code: Some(c), .. } if *p == phase && c == code
    )
}

/// Builds an env and an updater that has already downloaded the update (state `ready`).
fn with_ready_update(f: impl FnOnce(&Fx, &FakeEnv, &mut Updater<'_>)) {
    let fx = fx();
    let env = FakeEnv::new(&fx);
    let mut u = updater(&fx, &env, true, true);
    u.check(false);
    assert_eq!(
        u.model().state.kind_name(),
        "ready",
        "{:?}",
        u.model().state
    );
    f(&fx, &env, &mut u);
}

fn tamper(env: &FakeEnv, path: &str) {
    let mut files = env.files.borrow_mut();
    let b = files.get_mut(path).expect("the file to tamper with");
    b[0] ^= 0xff;
}

// ---------------------------------------------------------------------------------------------
// What is offered
// ---------------------------------------------------------------------------------------------

#[test]
fn a_forged_or_garbled_manifest_is_never_offered_or_downloaded() {
    let good = fx();
    let other = fx_with("0.2.0", None, 99);
    let good_json: Value = serde_json::to_value(&good.manifest).unwrap();

    let mut changed_url = good_json.clone();
    changed_url["url"] = json!("https://evil.example/setup.exe");
    let mut changed_hash = good_json.clone();
    changed_hash["sha256"] = json!("cd".repeat(32));
    let mut bit_flipped = good_json.clone();
    {
        let sig = bit_flipped["signature"].as_str().unwrap().to_owned();
        let mut chars: Vec<char> = sig.chars().collect();
        chars[4] = if chars[4] == 'A' { 'B' } else { 'A' };
        bit_flipped["signature"] = json!(chars.into_iter().collect::<String>());
    }
    let mut dropped_signature = good_json.clone();
    dropped_signature
        .as_object_mut()
        .unwrap()
        .remove("signature");

    let cases: Vec<(&str, String, &str)> = vec![
        (
            "other key",
            serde_json::to_string(&other.manifest).unwrap(),
            "bad-signature",
        ),
        ("changed url", changed_url.to_string(), "bad-signature"),
        ("changed hash", changed_hash.to_string(), "bad-signature"),
        (
            "flipped signature",
            bit_flipped.to_string(),
            "bad-signature",
        ),
        ("no signature", dropped_signature.to_string(), "malformed"),
        ("not json", "this is not json".to_owned(), "malformed"),
        (
            "truncated",
            good_json.to_string()[..40].to_owned(),
            "malformed",
        ),
    ];
    for (name, feed, code) in cases {
        let env = FakeEnv::new(&good);
        *env.feed.borrow_mut() = feed;
        let mut u = updater(&good, &env, true, true);
        u.check(false);
        assert!(
            is_error(&u, ErrorPhase::Check, code),
            "{name}: expected a check error {code}, got {:?}",
            u.model().state
        );
        assert!(
            env.download_offsets.borrow().is_empty() && env.files.borrow().is_empty(),
            "{name}: something was downloaded"
        );
    }
}

#[test]
fn a_newer_version_is_offered_and_the_same_or_an_older_one_is_not() {
    for (version, expect) in [
        ("0.2.0", "available"),
        (CURRENT, "up-to-date"),
        ("0.0.9", "up-to-date"),
    ] {
        let fx = fx_with(version, None, 11);
        let env = FakeEnv::new(&fx);
        let mut u = updater(&fx, &env, true, false);
        u.check(false);
        assert_eq!(u.model().state.kind_name(), expect, "version {version}");
    }
}

#[test]
fn a_fetch_failure_is_reported_not_thrown() {
    let fx = fx();
    let env = FakeEnv::new(&fx);
    *env.fetch_error.borrow_mut() = Some(UpdateError::new(UpdateErrorCode::Network, "offline"));
    let mut u = updater(&fx, &env, true, true);
    u.check(false);
    assert!(
        is_error(&u, ErrorPhase::Check, "network"),
        "{:?}",
        u.model().state
    );
    assert!(env.download_offsets.borrow().is_empty());
}

#[test]
fn the_settings_gate_decides_whether_a_check_goes_out() {
    let fx = fx();

    // Automatic checks off: nothing is fetched. A manual check still goes out.
    let env = FakeEnv::new(&fx);
    let mut u = updater(&fx, &env, false, false);
    u.check(false);
    assert!(
        env.fetch_calls.borrow().is_empty(),
        "an automatic check went out while disabled"
    );
    assert_eq!(u.model().state.kind_name(), "idle");
    u.check(true);
    assert_eq!(env.fetch_calls.borrow().len(), 1);
    assert_eq!(u.model().state.kind_name(), "available");

    // No feed address: a manual check says so, and nothing is fetched.
    let env = FakeEnv::new(&fx);
    let mut u = Updater::new(
        CURRENT,
        fx.kp.public_key.clone(),
        || UpdateSettings {
            enabled: true,
            auto_download: false,
            feed_url: "   ".to_owned(),
        },
        &env,
    );
    u.check(true);
    assert!(
        is_error(&u, ErrorPhase::Check, "no-feed"),
        "{:?}",
        u.model().state
    );
    assert!(env.fetch_calls.borrow().is_empty());

    // A development build is not updated.
    let env = FakeEnv::new(&fx);
    let mut u = Updater::new(
        "dev",
        fx.kp.public_key.clone(),
        || UpdateSettings {
            enabled: true,
            auto_download: true,
            feed_url: FEED.to_owned(),
        },
        &env,
    );
    u.check(true);
    assert!(
        is_error(&u, ErrorPhase::Check, "disabled"),
        "{:?}",
        u.model().state
    );
    assert!(env.fetch_calls.borrow().is_empty());
}

#[test]
fn a_minimum_version_above_the_installed_one_is_manual_only_and_never_downloads() {
    let fx = fx_with("0.2.0", Some("9.0.0"), 11);
    let env = FakeEnv::new(&fx);
    let mut u = updater(&fx, &env, true, true);
    u.check(false);
    assert!(
        matches!(
            &u.model().state,
            UpdateState::Available {
                manual_only: Some(true),
                ..
            }
        ),
        "{:?}",
        u.model().state
    );
    u.download();
    assert_eq!(u.model().state.kind_name(), "available");
    u.install_now();
    assert!(env.download_offsets.borrow().is_empty() && env.installer_calls.borrow().is_empty());
}

// ---------------------------------------------------------------------------------------------
// Downloading
// ---------------------------------------------------------------------------------------------

#[test]
fn a_download_that_does_not_match_the_manifest_is_deleted_and_never_installed() {
    // Same size, other bytes: the hash differs.
    let fx = fx();
    let env = FakeEnv::new(&fx);
    let mut wrong = fx.bytes.clone();
    wrong[10] ^= 0x55;
    *env.served.borrow_mut() = wrong;
    let mut u = updater(&fx, &env, true, true);
    u.check(false);
    assert!(
        is_error(&u, ErrorPhase::Download, "hash-mismatch"),
        "{:?}",
        u.model().state
    );
    assert!(
        env.files.borrow().is_empty(),
        "the bad file was kept: {:?}",
        env.files.borrow().keys()
    );
    u.install_now();
    assert!(env.installer_calls.borrow().is_empty() && env.exits.borrow().is_empty());

    // A shorter body: the size differs.
    let env = FakeEnv::new(&fx);
    *env.served.borrow_mut() = fx.bytes[..fx.bytes.len() - 10].to_vec();
    let mut u = updater(&fx, &env, true, true);
    u.check(false);
    assert!(
        is_error(&u, ErrorPhase::Download, "size-mismatch"),
        "{:?}",
        u.model().state
    );
    assert!(env.files.borrow().is_empty());
}

#[test]
fn a_failed_download_keeps_the_manifest_and_a_retry_succeeds() {
    let fx = fx();
    let env = FakeEnv::new(&fx);
    env.fail_download.set(true);
    let mut u = updater(&fx, &env, true, true);
    u.check(false);
    match &u.model().state {
        UpdateState::Error {
            phase: ErrorPhase::Download,
            manifest: Some(m),
            ..
        } => assert_eq!(m.version, "0.2.0"),
        other => panic!("expected a download error that keeps the manifest, got {other:?}"),
    }
    env.fail_download.set(false);
    u.download();
    assert_eq!(
        u.model().state.kind_name(),
        "ready",
        "{:?}",
        u.model().state
    );
    assert!(env.has(&FakeEnv::installer_path("0.2.0")));
}

#[test]
fn a_partial_file_is_resumed_from_its_length() {
    let fx = fx();
    let env = FakeEnv::new(&fx);
    let part = format!("{}.part", FakeEnv::installer_path("0.2.0"));
    env.put(&part, fx.bytes[..2000].to_vec());
    let mut u = updater(&fx, &env, true, true);
    u.check(false);
    assert_eq!(
        u.model().state.kind_name(),
        "ready",
        "{:?}",
        u.model().state
    );
    assert_eq!(*env.download_offsets.borrow(), vec![2000]);
    assert_eq!(
        env.files
            .borrow()
            .get(&FakeEnv::installer_path("0.2.0"))
            .cloned(),
        Some(fx.bytes.clone())
    );
    assert!(!env.has(&part), "the .part file was not renamed");
}

#[test]
fn an_intact_earlier_download_is_reused_without_a_transfer() {
    let fx = fx();
    let env = FakeEnv::new(&fx);
    env.put(&FakeEnv::installer_path("0.2.0"), fx.bytes.clone());
    let mut u = updater(&fx, &env, true, true);
    u.check(false);
    assert_eq!(u.model().state.kind_name(), "ready");
    assert!(
        env.download_offsets.borrow().is_empty(),
        "the file was downloaded again"
    );
}

#[test]
fn old_installers_are_removed_after_a_check_and_other_files_are_kept() {
    let fx = fx();
    let env = FakeEnv::new(&fx);
    let old = FakeEnv::installer_path("0.0.5");
    let old_part = format!("{old}.part");
    let notes = FakeEnv::path("notes.txt");
    env.put(&old, vec![1; 10]);
    env.put(&old_part, vec![1; 5]);
    env.put(&notes, b"keep me".to_vec());
    let mut u = updater(&fx, &env, true, false);
    u.check(false);
    assert!(
        !env.has(&old) && !env.has(&old_part),
        "old installers were kept"
    );
    assert!(
        env.has(&notes),
        "a file that is not an installer was removed"
    );
}

// ---------------------------------------------------------------------------------------------
// Installing
// ---------------------------------------------------------------------------------------------

#[test]
fn install_now_downloads_first_when_the_update_is_only_available() {
    let fx = fx();
    let env = FakeEnv::new(&fx);
    let mut u = updater(&fx, &env, true, false);
    u.check(false);
    assert_eq!(u.model().state.kind_name(), "available");
    u.install_now();
    let calls = env.installer_calls.borrow();
    assert_eq!(calls.len(), 1, "{:?}", u.model().state);
    assert_eq!(calls[0].0, FakeEnv::installer_path("0.2.0"));
    assert_eq!(
        calls[0].1,
        [
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/ZNRELAUNCH"
        ]
    );
    assert_eq!(*env.exits.borrow(), vec![0]);
}

#[test]
fn the_app_is_prepared_to_exit_before_the_installer_starts_and_a_second_click_does_nothing() {
    let fx = fx();
    let env = FakeEnv::new(&fx);
    let mut u = updater(&fx, &env, true, true).with_prepare_exit(|| {
        env.ops.borrow_mut().push("prepare".to_owned());
        Ok(())
    });
    u.check(false);
    u.install_now();
    u.install_now();
    assert_eq!(*env.ops.borrow(), ["prepare", "installer", "exit"]);
}

#[test]
fn the_installer_is_checked_again_right_before_it_runs() {
    with_ready_update(|_fx, env, u| {
        let path = FakeEnv::installer_path("0.2.0");
        tamper(env, &path);
        u.install_now();
        assert!(
            env.installer_calls.borrow().is_empty(),
            "a tampered installer ran"
        );
        assert!(
            env.exits.borrow().is_empty(),
            "the app exited for a tampered installer"
        );
        assert!(!env.has(&path), "the tampered installer was kept");
        assert!(
            matches!(
                &u.model().state,
                UpdateState::Error {
                    phase: ErrorPhase::Install,
                    ..
                }
            ),
            "{:?}",
            u.model().state
        );
    });
}

#[test]
fn an_installer_that_fails_to_start_keeps_the_app_running_and_says_so() {
    with_ready_update(|_fx, env, u| {
        env.fail_installer.set(true);
        u.install_now();
        assert!(
            env.exits.borrow().is_empty(),
            "the app exited although the installer did not start"
        );
        match &u.model().state {
            UpdateState::Error {
                phase: ErrorPhase::Install,
                message,
                code,
                ..
            } => {
                assert!(
                    message.starts_with("Could not start the installer"),
                    "{message}"
                );
                assert_eq!(code.as_deref(), Some("installer"));
            }
            other => panic!("expected an install error, got {other:?}"),
        }
    });
}

#[test]
fn install_on_exit_runs_the_installer_once_after_a_normal_verified_exit_without_relaunch() {
    let fx = fx();
    let env = FakeEnv::new(&fx);
    let mut u = updater(&fx, &env, true, false);
    u.check(false);
    u.set_install_on_exit(true);
    assert_eq!(
        u.model().state.kind_name(),
        "ready",
        "{:?}",
        u.model().state
    );
    assert!(u.model().install_on_exit);

    u.prepare_for_exit();
    u.on_exit(0);
    {
        let calls = env.installer_calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1,
            ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]
        );
    }
    u.on_exit(0);
    assert_eq!(
        env.installer_calls.borrow().len(),
        1,
        "the installer ran twice"
    );
    assert!(
        env.exits.borrow().is_empty(),
        "on-exit installing must not exit the app again"
    );
}

#[test]
fn install_on_exit_does_nothing_after_a_crash_exit() {
    with_ready_update(|_fx, env, u| {
        u.set_install_on_exit(true);
        u.prepare_for_exit();
        u.on_exit(1);
        assert!(env.installer_calls.borrow().is_empty());
    });
}

#[test]
fn install_on_exit_does_nothing_when_it_was_not_prepared_or_not_asked_for() {
    // Asked for, but the exit was never prepared (nothing was verified).
    with_ready_update(|_fx, env, u| {
        u.set_install_on_exit(true);
        u.on_exit(0);
        assert!(
            env.installer_calls.borrow().is_empty(),
            "ran without a verified exit"
        );
    });
    // Prepared, but install-on-exit is off.
    with_ready_update(|_fx, env, u| {
        u.prepare_for_exit();
        u.on_exit(0);
        assert!(
            env.installer_calls.borrow().is_empty(),
            "ran with install-on-exit off"
        );
    });
}

#[test]
fn install_on_exit_does_nothing_when_the_downloaded_file_was_tampered_with() {
    with_ready_update(|_fx, env, u| {
        u.set_install_on_exit(true);
        tamper(env, &FakeEnv::installer_path("0.2.0"));
        u.prepare_for_exit();
        u.on_exit(0);
        assert!(
            env.installer_calls.borrow().is_empty(),
            "a tampered installer ran on exit"
        );
    });
}
