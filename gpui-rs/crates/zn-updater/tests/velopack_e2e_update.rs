#![cfg(all(feature = "velopack", not(target_arch = "wasm32")))]
//! Cross-platform end-to-end integration tests for Zinc's Velopack auto-updater backend
//! (`zn_updater::velopack_update`).
//!
//! Exercises the full update lifecycle on Windows, macOS, and Linux without touching the
//! real `%LOCALAPPDATA%\Zinc`, `/Applications`, or `data/library.sqlite`:
//! 1. Local HTTP feed (`HttpSource`) 0.5.5 -> 0.6.0: check, download with monotonic progress,
//!    spawn a real OS dummy process, launch a compiled standalone helper updater (`Update.exe` /
//!    `UpdateMac` / `UpdateNix`) with `--waitPid`, verify receipt + updated manifest, and
//!    confirm a follow-up check reports `UpToDate`.
//! 2. Tampered SHA-256 `.nupkg` rejected before staging inside `packages/`.
//! 3. Local folder feed (`FileSource`) 0.5.5 -> 0.6.0 -> `UpToDate`.
//! 4. Word add-in lock check blocks when `WINWORD.EXE` is running with `CodeBase` under
//!    `current\` (preserving the downloaded `.nupkg`) and permits updates when `CodeBase`
//!    lives outside `current\`.
//! 5. Pre-existing verified `.nupkg` in `packages/` skips redundant HTTP fetches on retry.
//! 6. An update is refused without a key, or without a package list signed by that key that
//!    names the offered version and hash.
//!
//! The lists are signed with a key made for the test run.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use tiny_http::{Header, Response, Server, StatusCode};
use velopack::locator::VelopackLocatorConfig;
use zn_base::util::base64::encode_base64;
use zn_base::util::sha256::{Sha256, sha256_hex};
use zn_updater::updater::{UpdateCheckOutcome, UpdateError};
use zn_updater::velopack_update::{
    SIGNED_PACKAGES_FILE, SIGNED_PACKAGES_SIGNATURE_FILE, check_external_addin_lock_in_dir,
    check_for_update_from, download_update_with_locator, wait_exit_then_apply_with_options,
};

/// Serialize tests sharing `velopack_update`'s process-global `STAGED_UPDATE` slot.
static TEST_MUTEX: Mutex<()> = Mutex::new(());

#[cfg(target_os = "windows")]
const CHANNEL: &str = "win";
#[cfg(target_os = "macos")]
const CHANNEL: &str = "osx";
#[cfg(target_os = "linux")]
const CHANNEL: &str = "linux";

#[cfg(target_os = "windows")]
const UPDATER_BIN_NAME: &str = "Update.exe";
#[cfg(target_os = "macos")]
const UPDATER_BIN_NAME: &str = "UpdateMac";
#[cfg(target_os = "linux")]
const UPDATER_BIN_NAME: &str = "UpdateNix";

#[cfg(target_os = "windows")]
const MAIN_EXE_NAME: &str = "zinc-gpui.exe";
#[cfg(not(target_os = "windows"))]
const MAIN_EXE_NAME: &str = "zinc-gpui";

const PKG_ID: &str = "Zinc";
const PKG_FILENAME_060: &str = "Zinc-0.6.0-full.nupkg";
const OLD_VERSION: &str = "0.5.5";
const NEW_VERSION: &str = "0.6.0";

/// Minimal RAII temporary directory (no external `tempfile` crate needed).
struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "zn-velo-e2e-{label}-{}-{id}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create test temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Stand-in Velopack updater binary compiled once per test process with `rustc`.
///
/// Modes:
/// - `--sleep-ms <ms>`: acts as a running app process with a real OS PID.
/// - `apply --package <p> [--waitPid <pid>] [--silent] [--norestart] --root <r> --packageDir <d>`:
///   waits for `<pid>` to exit, verifies `<p>` exists inside `<d>`, updates `sq.version` from
///   `0.5.5` to `0.6.0`, and writes `update_applied_receipt.txt`.
const HELPER_UPDATER_SRC: &str = r#"
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

fn pid_is_alive(pid: u32) -> bool {
    #[cfg(target_os = "windows")]
    {
        let filter = format!("PID eq {pid}");
        let output = std::process::Command::new("tasklist.exe")
            .args(["/FI", &filter, "/NH", "/FO", "CSV"])
            .output();
        match output {
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stdout);
                let needle = format!(",\"{pid}\",");
                text.lines().any(|line| line.contains(&needle))
            }
            Err(_) => false,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        // On Unix, `kill -0 <pid>` succeeds while the process exists (and returns non-zero once
        // exited and reaped by the parent's waiter thread).
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

fn find_manifest_path(root: &Path) -> Option<PathBuf> {
    let candidates = if root.is_file() {
        let parent = root.parent()?;
        vec![parent.join("appimage_mount").join("usr").join("bin").join("sq.version")]
    } else {
        vec![
            root.join("current").join("sq.version"),
            root.join("Contents").join("MacOS").join("sq.version"),
            root.join("Contents").join("Resources").join("sq.version"),
            root.join("usr").join("bin").join("sq.version"),
        ]
    };
    candidates.into_iter().find(|p| p.is_file())
}

fn atomic_write(path: &Path, content: &str) {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, content).expect("write temp file");
    let _ = fs::remove_file(path);
    fs::rename(&tmp, path).expect("rename temp file");
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--sleep-ms") {
        let ms: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(200);
        thread::sleep(Duration::from_millis(ms));
        return;
    }

    if args.first().map(String::as_str) != Some("apply") {
        eprintln!("unexpected helper args: {args:?}");
        std::process::exit(2);
    }

    let mut package: Option<PathBuf> = None;
    let mut wait_pid: Option<u32> = None;
    let mut root: Option<PathBuf> = None;
    let mut package_dir: Option<PathBuf> = None;
    let mut silent = false;
    let mut norestart = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--package" => {
                package = args.get(i + 1).map(PathBuf::from);
                i += 2;
            }
            "--waitPid" => {
                wait_pid = args.get(i + 1).and_then(|s| s.parse().ok());
                i += 2;
            }
            "--root" => {
                root = args.get(i + 1).map(PathBuf::from);
                i += 2;
            }
            "--packageDir" => {
                package_dir = args.get(i + 1).map(PathBuf::from);
                i += 2;
            }
            "--silent" => {
                silent = true;
                i += 1;
            }
            "--norestart" => {
                norestart = true;
                i += 1;
            }
            "--" => break,
            _ => {
                i += 1;
            }
        }
    }

    let pkg = package.expect("missing --package");
    let pkg_dir = package_dir.expect("missing --packageDir");
    let root_path = root.expect("missing --root");

    let mut waited_for_exit = false;
    if let Some(pid) = wait_pid {
        if pid > 0 {
            let deadline = Instant::now() + Duration::from_secs(10);
            while pid_is_alive(pid) {
                if Instant::now() >= deadline {
                    eprintln!("timed out waiting for pid {pid}");
                    std::process::exit(3);
                }
                thread::sleep(Duration::from_millis(25));
            }
            waited_for_exit = true;
        }
    }

    if !pkg.is_file() {
        eprintln!("package not found: {}", pkg.display());
        std::process::exit(4);
    }
    let pkg_canon = fs::canonicalize(&pkg).expect("canon package");
    let dir_canon = fs::canonicalize(&pkg_dir).expect("canon packageDir");
    if pkg_canon.parent() != Some(dir_canon.as_path()) {
        eprintln!(
            "package {} is not directly inside {}",
            pkg_canon.display(),
            dir_canon.display()
        );
        std::process::exit(5);
    }

    let manifest_path = find_manifest_path(&root_path).expect("sq.version not found");
    let manifest_xml = fs::read_to_string(&manifest_path).expect("read sq.version");
    let updated_xml = manifest_xml.replace("<version>0.5.5</version>", "<version>0.6.0</version>");
    if updated_xml == manifest_xml {
        eprintln!("manifest did not contain 0.5.5: {manifest_xml}");
        std::process::exit(6);
    }
    atomic_write(&manifest_path, &updated_xml);

    let receipt_dir = if root_path.is_file() {
        root_path.parent().expect("root parent").to_path_buf()
    } else {
        root_path.clone()
    };
    let receipt_path = receipt_dir.join("update_applied_receipt.txt");
    let receipt = format!(
        "silent={silent}\n\
         norestart={norestart}\n\
         package={}\n\
         waitPid={}\n\
         root={}\n\
         packageDir={}\n\
         waited_for_pid_exit={waited_for_exit}\n\
         manifest_updated={}\n\
         raw_args={}\n",
        pkg.display(),
        wait_pid.map(|p| p.to_string()).unwrap_or_default(),
        root_path.display(),
        pkg_dir.display(),
        manifest_path.display(),
        args.join(" "),
    );
    atomic_write(&receipt_path, &receipt);
}
"#;

fn helper_updater_binary() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!(
            "zn-velopack-e2e-helper-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create helper build dir");
        let src = dir.join("helper_updater.rs");
        fs::write(&src, HELPER_UPDATER_SRC).expect("write helper updater source");

        let out = dir.join(UPDATER_BIN_NAME);
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
        let status = Command::new(&rustc)
            .args([
                "--edition",
                "2021",
                "-O",
                "-o",
                out.to_str().expect("utf8 helper path"),
                src.to_str().expect("utf8 helper src path"),
            ])
            .status()
            .expect("invoke rustc to build helper updater");
        assert!(status.success(), "rustc failed to compile helper updater: {status}");
        set_executable(&out);
        out
    })
    .as_path()
}

#[cfg(unix)]
fn set_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path).expect("stat helper").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod +x helper");
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) {}

fn nuspec_xml(version: &str, notes: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://schemas.microsoft.com/packaging/2010/07/nuspec.xsd">
  <metadata>
    <id>{PKG_ID}</id>
    <title>Zinc</title>
    <authors>Zinc</authors>
    <description>Zinc test package</description>
    <version>{version}</version>
    <channel>{CHANNEL}</channel>
    <mainExe>{MAIN_EXE_NAME}</mainExe>
    <os>{CHANNEL}</os>
    <releaseNotes>{notes}</releaseNotes>
  </metadata>
</package>
"#
    )
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Pure-Rust stored-method ZIP writer (zero extra crate dependencies).
fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut local = Vec::new();
    let mut central = Vec::new();

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let size = u32::try_from(data.len()).expect("zip entry fits u32");
        let name_len = u16::try_from(name_bytes.len()).expect("zip name fits u16");
        let offset = u32::try_from(local.len()).expect("zip offset fits u32");

        // Local file header
        local.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        local.extend_from_slice(&20u16.to_le_bytes()); // version needed
        local.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8
        local.extend_from_slice(&0u16.to_le_bytes()); // method = STORE
        local.extend_from_slice(&0u16.to_le_bytes()); // mod time
        local.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&name_len.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes()); // extra len
        local.extend_from_slice(name_bytes);
        local.extend_from_slice(data);

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8
        central.extend_from_slice(&0u16.to_le_bytes()); // method = STORE
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(local.len()).expect("cd offset fits u32");
    let cd_size = u32::try_from(central.len()).expect("cd size fits u32");
    let count = u16::try_from(entries.len()).expect("entry count fits u16");

    let mut out = local;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes()); // EOCD
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

/// Pure-Rust SHA-1 (RFC 3174) returning uppercase hex (matches Velopack's checksum format).
fn sha1_hex_upper(data: &[u8]) -> String {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.chunks_exact(64) {
        for (i, slot) in w.iter_mut().take(16).enumerate() {
            let off = i * 4;
            *slot = u32::from_be_bytes([
                chunk[off],
                chunk[off + 1],
                chunk[off + 2],
                chunk[off + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    format!("{h0:08X}{h1:08X}{h2:08X}{h3:08X}{h4:08X}")
}

/// Build a valid `.nupkg` ZIP for `version`.
///
/// Includes `Zinc.nuspec`, a payload under `lib/native/<mainExe>`, and `Squirrel.exe` containing
/// the compiled helper binary so Windows `UpdateManager::download_updates` extracts a working
/// updater instead of overwriting `Update.exe` with dummy bytes.
fn build_nupkg_bytes(version: &str, notes: &str) -> Vec<u8> {
    let nuspec = nuspec_xml(version, notes);
    let exe_entry = format!("lib/native/{MAIN_EXE_NAME}");
    let exe_payload = format!("zinc-test-payload-{version}");
    let helper_bytes = fs::read(helper_updater_binary()).expect("read helper updater bytes");
    build_stored_zip(&[
        ("Zinc.nuspec", nuspec.as_bytes()),
        (&exe_entry, exe_payload.as_bytes()),
        ("Squirrel.exe", &helper_bytes),
    ])
}

fn build_feed_json(version: &str, file_name: &str, nupkg_bytes: &[u8], notes: &str) -> String {
    let sha1 = sha1_hex_upper(nupkg_bytes);
    let sha256 = sha256_hex(nupkg_bytes).to_ascii_uppercase();
    let feed = json!({
        "Assets": [
            {
                "PackageId": PKG_ID,
                "Version": version,
                "Type": "Full",
                "FileName": file_name,
                "SHA1": sha1,
                "SHA256": sha256,
                "Size": nupkg_bytes.len() as u64,
                "NotesMarkdown": notes,
                "NotesHtml": format!("<p>{notes}</p>"),
            }
        ]
    });
    serde_json::to_string_pretty(&feed).expect("serialize feed json")
}

struct FakeInstall {
    locator: VelopackLocatorConfig,
    receipt_path: PathBuf,
    manifest_path: PathBuf,
    packages_dir: PathBuf,
}

fn setup_fake_install(root: &Path, version: &str) -> FakeInstall {
    let helper = helper_updater_binary();
    let packages_dir = root.join("packages");
    fs::create_dir_all(&packages_dir).expect("create packages dir");

    #[cfg(target_os = "windows")]
    let (root_app_dir, current_dir, update_exe, manifest_path, receipt_path, is_portable) = {
        let app_root = root.join("app");
        let current = app_root.join("current");
        fs::create_dir_all(&current).expect("create current dir");
        (
            app_root.clone(),
            current.clone(),
            app_root.join(UPDATER_BIN_NAME),
            current.join("sq.version"),
            app_root.join("update_applied_receipt.txt"),
            false,
        )
    };

    #[cfg(target_os = "macos")]
    let (root_app_dir, current_dir, update_exe, manifest_path, receipt_path, is_portable) = {
        let app_bundle = root.join("Zinc.app");
        let macos_dir = app_bundle.join("Contents").join("MacOS");
        fs::create_dir_all(&macos_dir).expect("create Contents/MacOS");
        (
            app_bundle.clone(),
            macos_dir.clone(),
            macos_dir.join(UPDATER_BIN_NAME),
            macos_dir.join("sq.version"),
            app_bundle.join("update_applied_receipt.txt"),
            true,
        )
    };

    #[cfg(target_os = "linux")]
    let (root_app_dir, current_dir, update_exe, manifest_path, receipt_path, is_portable) = {
        let mount_bin = root.join("appimage_mount").join("usr").join("bin");
        fs::create_dir_all(&mount_bin).expect("create appimage usr/bin");
        let appimage = root.join("Zinc.AppImage");
        fs::write(&appimage, b"dummy-appimage").expect("write dummy appimage");
        (
            appimage,
            mount_bin.clone(),
            mount_bin.join(UPDATER_BIN_NAME),
            mount_bin.join("sq.version"),
            root.join("update_applied_receipt.txt"),
            true,
        )
    };

    fs::copy(helper, &update_exe).expect("copy helper updater binary");
    set_executable(&update_exe);
    fs::write(&manifest_path, nuspec_xml(version, "initial install")).expect("write sq.version");

    FakeInstall {
        locator: VelopackLocatorConfig {
            RootAppDir: root_app_dir,
            UpdateExePath: update_exe,
            PackagesDir: packages_dir.clone(),
            ManifestPath: manifest_path.clone(),
            CurrentBinaryDir: current_dir,
            IsPortable: is_portable,
        },
        receipt_path,
        manifest_path,
        packages_dir,
    }
}

/// A signing key made for this test run; it has nothing to do with the release key.
static TEST_KEY: LazyLock<SigningKey> = LazyLock::new(|| new_key("release"));

fn new_key(label: &str) -> SigningKey {
    let mut seed = Sha256::new();
    seed.update(label.as_bytes());
    seed.update(&std::process::id().to_le_bytes());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    seed.update(&now.to_le_bytes());
    SigningKey::from_bytes(&seed.finalize())
}

fn public_key() -> String {
    encode_base64(TEST_KEY.verifying_key().as_bytes())
}

/// The package list a release carries, and its signature.
#[derive(Clone)]
struct SignedList {
    list: String,
    signature: String,
}

fn sign_list(key: &SigningKey, version: &str, file_name: &str, nupkg: &[u8]) -> SignedList {
    let list = json!({
        "packages": [{
            "file": file_name,
            "version": version,
            "size": nupkg.len() as u64,
            "sha256": sha256_hex(nupkg),
        }]
    })
    .to_string();
    let signature = encode_base64(&key.sign(list.as_bytes()).to_bytes());
    SignedList { list, signature }
}

/// The list the release process signs for the 0.6.0 package.
fn signed_060(nupkg: &[u8]) -> SignedList {
    sign_list(&TEST_KEY, NEW_VERSION, PKG_FILENAME_060, nupkg)
}

struct FeedServer {
    base_url: String,
    nupkg_hits: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl FeedServer {
    fn start(
        feed_json: String,
        nupkg_name: String,
        nupkg_bytes: Vec<u8>,
        signed: Option<SignedList>,
    ) -> Self {
        let server = Server::http("127.0.0.1:0").expect("bind loopback feed server");
        let port = server
            .server_addr()
            .to_ip()
            .expect("ip addr")
            .port();
        let base_url = format!("http://127.0.0.1:{port}");
        let feed_path = format!("/releases.{CHANNEL}.json");
        let pkg_path = format!("/{nupkg_name}");
        let nupkg_hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let hits_bg = Arc::clone(&nupkg_hits);
        let stop_bg = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(50)) else {
                    continue;
                };
                let url = req.url().split('?').next().unwrap_or(req.url());
                let release_file = url.strip_prefix('/');
                if let Some(signed) = &signed
                    && release_file == Some(SIGNED_PACKAGES_FILE)
                {
                    let _ = req.respond(Response::from_string(signed.list.clone()));
                } else if let Some(signed) = &signed
                    && release_file == Some(SIGNED_PACKAGES_SIGNATURE_FILE)
                {
                    let _ = req.respond(Response::from_string(signed.signature.clone()));
                } else if url == feed_path {
                    let mut resp = Response::from_string(feed_json.clone());
                    if let Ok(hdr) = Header::from_bytes("Content-Type", "application/json") {
                        resp = resp.with_header(hdr);
                    }
                    let _ = req.respond(resp);
                } else if url == pkg_path {
                    hits_bg.fetch_add(1, Ordering::SeqCst);
                    let mut resp = Response::from_data(nupkg_bytes.clone());
                    if let Ok(hdr) = Header::from_bytes("Content-Type", "application/octet-stream") {
                        resp = resp.with_header(hdr);
                    }
                    let _ = req.respond(resp);
                } else {
                    let _ = req.respond(
                        Response::from_string("not found").with_status_code(StatusCode(404)),
                    );
                }
            }
        });

        Self {
            base_url,
            nupkg_hits,
            stop,
            thread: Some(thread),
        }
    }

    fn nupkg_request_count(&self) -> usize {
        self.nupkg_hits.load(Ordering::SeqCst)
    }
}

impl Drop for FeedServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn wait_for_receipt(receipt_path: &Path, timeout: Duration) -> BTreeMap<String, String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = fs::read_to_string(receipt_path) {
            if text.contains("raw_args=") {
                let mut map = BTreeMap::new();
                for line in text.lines() {
                    if let Some((k, v)) = line.split_once('=') {
                        map.insert(k.to_owned(), v.to_owned());
                    }
                }
                return map;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for updater receipt at {}",
            receipt_path.display()
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn e2e_http_feed_0_5_5_to_0_6_0_check_download_wait_pid_apply_and_up_to_date() {
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TestDir::new("http-e2e");
    let install = setup_fake_install(tmp.path(), OLD_VERSION);

    // Sanity-check pure-Rust checksum/CRC helpers against canonical RFC vectors.
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(
        sha1_hex_upper(b"hello world"),
        "2AAE6C35C94FCFB415DBE95F408B9CE91EE846ED"
    );

    let notes = "Fix silent Velopack updates";
    let nupkg = build_nupkg_bytes(NEW_VERSION, notes);
    let feed = build_feed_json(NEW_VERSION, PKG_FILENAME_060, &nupkg, notes);
    let server = FeedServer::start(
        feed,
        PKG_FILENAME_060.to_owned(),
        nupkg.clone(),
        Some(signed_060(&nupkg)),
    );

    let outcome = check_for_update_from(
        &server.base_url,
        Some(install.locator.clone()),
        Some(&public_key()),
    );
    let UpdateCheckOutcome::UpdateAvailable(manifest) = outcome else {
        panic!("expected UpdateAvailable for 0.6.0, got {outcome:?}");
    };
    assert_eq!(manifest.version, NEW_VERSION);
    assert_eq!(manifest.size, nupkg.len() as u64);
    assert_eq!(manifest.notes, notes);

    let mut progress = Vec::<(u64, u64)>::new();
    let downloaded = download_update_with_locator(Some(install.locator.clone()), &mut |recv, tot| {
        progress.push((recv, tot));
    })
    .expect("download 0.6.0 nupkg");

    let expected_pkg = install.packages_dir.join(PKG_FILENAME_060);
    assert_eq!(downloaded, expected_pkg);
    assert!(expected_pkg.is_file(), "downloaded nupkg must exist in packages/");
    assert_eq!(fs::read(&expected_pkg).expect("read pkg"), nupkg);
    assert_eq!(server.nupkg_request_count(), 1);

    let expected_size = nupkg.len() as u64;
    assert_eq!(progress.first().copied(), Some((0, expected_size)));
    assert_eq!(progress.last().copied(), Some((expected_size, expected_size)));
    for pair in progress.windows(2) {
        assert!(
            pair[1].0 >= pair[0].0 && pair[1].1 == expected_size,
            "progress must be monotonic: {progress:?}"
        );
    }

    // Spawn a real dummy 0.5.5 process and reap it on a background thread so Unix never leaves a zombie.
    let mut dummy_app = Command::new(helper_updater_binary())
        .args(["--sleep-ms", "250"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn dummy 0.5.5 process");
    let dummy_pid = dummy_app.id();
    let reaper = thread::spawn(move || dummy_app.wait().expect("reap dummy process"));

    wait_exit_then_apply_with_options(
        Some(install.locator.clone()),
        Some(dummy_pid),
        false,
        &[],
    )
    .expect("launch helper updater with --waitPid");

    let receipt = wait_for_receipt(&install.receipt_path, Duration::from_secs(15));
    assert!(reaper.join().expect("join reaper").success());
    assert_eq!(receipt.get("silent").map(String::as_str), Some("true"));
    assert_eq!(receipt.get("norestart").map(String::as_str), Some("true"));
    let dummy_pid_str = dummy_pid.to_string();
    assert_eq!(
        receipt.get("waitPid").map(String::as_str),
        Some(dummy_pid_str.as_str())
    );
    assert_eq!(
        receipt.get("waited_for_pid_exit").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        receipt.get("package").map(String::as_str),
        Some(expected_pkg.to_string_lossy().as_ref())
    );
    assert_eq!(
        receipt.get("root").map(String::as_str),
        Some(install.locator.RootAppDir.to_string_lossy().as_ref())
    );
    assert_eq!(
        receipt.get("packageDir").map(String::as_str),
        Some(install.packages_dir.to_string_lossy().as_ref())
    );

    let updated_manifest = fs::read_to_string(&install.manifest_path).expect("read updated manifest");
    assert!(
        updated_manifest.contains("<version>0.6.0</version>"),
        "expected updated sq.version to contain 0.6.0, got: {updated_manifest}"
    );

    let after = check_for_update_from(
        &server.base_url,
        Some(install.locator),
        Some(&public_key()),
    );
    assert!(
        matches!(after, UpdateCheckOutcome::UpToDate),
        "expected UpToDate after apply, got {after:?}"
    );
}

#[test]
fn e2e_updates_without_a_matching_signed_list_are_refused() {
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TestDir::new("unsigned");
    let install = setup_fake_install(tmp.path(), OLD_VERSION);

    let notes = "signed release";
    let nupkg = build_nupkg_bytes(NEW_VERSION, notes);
    let feed = build_feed_json(NEW_VERSION, PKG_FILENAME_060, &nupkg, notes);
    let key = public_key();

    // A different package under the same name, with a feed that matches it.
    let swapped = build_nupkg_bytes(NEW_VERSION, "swapped");
    let swapped_feed = build_feed_json(NEW_VERSION, PKG_FILENAME_060, &swapped, notes);
    // The real 0.6.0 package and its real list, offered as a later version.
    let replayed_feed = build_feed_json("0.7.0", PKG_FILENAME_060, &nupkg, notes);

    let other_key = new_key("attacker");
    let cases = [
        ("no signature", &feed, &nupkg, None, Some(key.as_str()), "signature"),
        (
            "wrong key",
            &feed,
            &nupkg,
            Some(sign_list(&other_key, NEW_VERSION, PKG_FILENAME_060, &nupkg)),
            Some(key.as_str()),
            "signature",
        ),
        (
            "changed package hash",
            &swapped_feed,
            &swapped,
            Some(signed_060(&nupkg)),
            Some(key.as_str()),
            "not in the signed package list",
        ),
        (
            "list of another version",
            &replayed_feed,
            &nupkg,
            Some(signed_060(&nupkg)),
            Some(key.as_str()),
            "not in the signed package list",
        ),
        (
            "no key in the build",
            &feed,
            &nupkg,
            Some(signed_060(&nupkg)),
            None,
            "no update key",
        ),
    ];
    for (case, feed, package, signed, key, expected) in cases {
        let server = FeedServer::start(
            feed.clone(),
            PKG_FILENAME_060.to_owned(),
            package.clone(),
            signed,
        );
        let outcome =
            check_for_update_from(&server.base_url, Some(install.locator.clone()), key);
        let UpdateCheckOutcome::Error(message) = outcome else {
            panic!("{case}: expected a refusal, got {outcome:?}");
        };
        assert!(message.contains(expected), "{case}: {message}");
        assert!(
            download_update_with_locator(Some(install.locator.clone()), &mut |_, _| {}).is_err(),
            "{case}: nothing may be staged"
        );
        assert_eq!(server.nupkg_request_count(), 0, "{case}");
    }
}

#[test]
fn e2e_tampered_sha256_nupkg_is_rejected_before_staging_in_packages() {
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TestDir::new("tampered-sha256");
    let install = setup_fake_install(tmp.path(), OLD_VERSION);

    let valid_nupkg = build_nupkg_bytes(NEW_VERSION, "valid");
    let feed = build_feed_json(NEW_VERSION, PKG_FILENAME_060, &valid_nupkg, "valid");
    let signed = signed_060(&valid_nupkg);

    // Flip one byte while keeping the exact same byte length so SHA-256 verification catches it.
    let mut tampered = valid_nupkg;
    let mid = tampered.len() / 2;
    tampered[mid] ^= 0xFF;

    let server = FeedServer::start(feed, PKG_FILENAME_060.to_owned(), tampered, Some(signed));

    let outcome = check_for_update_from(
        &server.base_url,
        Some(install.locator.clone()),
        Some(&public_key()),
    );
    assert!(
        matches!(outcome, UpdateCheckOutcome::UpdateAvailable(_)),
        "expected UpdateAvailable, got {outcome:?}"
    );

    let err = download_update_with_locator(Some(install.locator), &mut |_, _| {})
        .expect_err("tampered nupkg must be rejected");
    assert!(
        matches!(err, UpdateError::Installer(ref msg) if msg.to_ascii_lowercase().contains("checksum")),
        "expected checksum error, got {err:?}"
    );

    let staged_nupkgs: Vec<_> = fs::read_dir(&install.packages_dir)
        .expect("list packages dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".nupkg"))
        .collect();
    assert!(
        staged_nupkgs.is_empty(),
        "tampered download must not leave any .nupkg in packages/, found {staged_nupkgs:?}"
    );
}

#[test]
fn e2e_file_source_local_directory_feed_updates_0_5_5_to_0_6_0() {
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TestDir::new("file-source");
    let install = setup_fake_install(tmp.path(), OLD_VERSION);

    let releases_dir = tmp.path().join("releases");
    fs::create_dir_all(&releases_dir).expect("create releases dir");
    let nupkg = build_nupkg_bytes(NEW_VERSION, "local folder feed");
    let feed = build_feed_json(NEW_VERSION, PKG_FILENAME_060, &nupkg, "local folder feed");
    fs::write(releases_dir.join(format!("releases.{CHANNEL}.json")), feed)
        .expect("write local releases json");
    fs::write(releases_dir.join(PKG_FILENAME_060), &nupkg).expect("write local nupkg");
    let signed = signed_060(&nupkg);
    fs::write(releases_dir.join(SIGNED_PACKAGES_FILE), signed.list).expect("write list");
    fs::write(
        releases_dir.join(SIGNED_PACKAGES_SIGNATURE_FILE),
        signed.signature,
    )
    .expect("write signature");

    let source = releases_dir.to_string_lossy().into_owned();
    let outcome =
        check_for_update_from(&source, Some(install.locator.clone()), Some(&public_key()));
    let UpdateCheckOutcome::UpdateAvailable(manifest) = outcome else {
        panic!("expected UpdateAvailable from FileSource, got {outcome:?}");
    };
    assert_eq!(manifest.version, NEW_VERSION);

    let downloaded = download_update_with_locator(Some(install.locator.clone()), &mut |_, _| {})
        .expect("download from FileSource");
    assert_eq!(downloaded, install.packages_dir.join(PKG_FILENAME_060));
    assert!(downloaded.is_file());

    wait_exit_then_apply_with_options(Some(install.locator.clone()), Some(0), false, &[])
        .expect("apply from FileSource");

    let receipt = wait_for_receipt(&install.receipt_path, Duration::from_secs(15));
    assert_eq!(receipt.get("silent").map(String::as_str), Some("true"));
    assert_eq!(receipt.get("norestart").map(String::as_str), Some("true"));

    let after = check_for_update_from(&source, Some(install.locator), Some(&public_key()));
    assert!(
        matches!(after, UpdateCheckOutcome::UpToDate),
        "expected UpToDate after FileSource apply, got {after:?}"
    );
}

#[test]
fn e2e_word_addin_in_current_blocks_apply_preserving_package_while_external_addin_permits_update() {
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TestDir::new("word-addin-lock");
    let install = setup_fake_install(tmp.path(), OLD_VERSION);

    // Pre-stage a verified package inside packages/ as if download already completed.
    let nupkg = build_nupkg_bytes(NEW_VERSION, "word addin retry");
    let staged_pkg = install.packages_dir.join(PKG_FILENAME_060);
    let mut f = fs::File::create(&staged_pkg).expect("create staged pkg");
    f.write_all(&nupkg).expect("write staged pkg");
    drop(f);

    let current_dir = Path::new(r"C:\Users\Jane Doe\AppData\Local\Zinc\current");
    let inside_uri =
        "file:///C:/Users/Jane%20Doe/AppData/Local/Zinc/current/word/addin/ZoteroNextWord.dll";
    let external_uri =
        "file:///C:/Users/Jane%20Doe/AppData/Local/zinc-word-addin/v0.6.0/word/addin/ZoteroNextWord.dll";

    // Blocked when WINWORD.EXE is running with add-in loaded from inside `current\`.
    let blocked = check_external_addin_lock_in_dir(current_dir, true, Some(inside_uri))
        .expect_err("running Word holding DLL inside current/ must block update");
    let UpdateError::Installer(msg) = blocked else {
        panic!("expected UpdateError::Installer, got {blocked:?}");
    };
    assert!(
        msg.starts_with("Close Microsoft Word"),
        "expected actionable plain-language message, got: {msg}"
    );
    assert!(
        !msg.to_ascii_lowercase().contains("velopack"),
        "user-facing error must not leak internal jargon: {msg}"
    );
    assert!(
        staged_pkg.is_file(),
        "blocking apply must preserve the downloaded .nupkg for immediate retry"
    );

    // Permitted when Word is running with the add-in deployed outside `current\`.
    assert!(check_external_addin_lock_in_dir(current_dir, true, Some(external_uri)).is_ok());

    // Permitted when Word is closed or when no add-in CodeBase is registered.
    assert!(check_external_addin_lock_in_dir(current_dir, false, Some(inside_uri)).is_ok());
    assert!(check_external_addin_lock_in_dir(current_dir, true, None).is_ok());
}

#[test]
fn e2e_already_downloaded_verified_package_skips_redundant_network_fetch() {
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TestDir::new("skip-redownload");
    let install = setup_fake_install(tmp.path(), OLD_VERSION);

    let nupkg = build_nupkg_bytes(NEW_VERSION, "already downloaded");
    let feed = build_feed_json(NEW_VERSION, PKG_FILENAME_060, &nupkg, "already downloaded");
    let server = FeedServer::start(
        feed,
        PKG_FILENAME_060.to_owned(),
        nupkg.clone(),
        Some(signed_060(&nupkg)),
    );

    // Pre-populate packages/Zinc-0.6.0-full.nupkg (simulates retrying after closing Word).
    let staged_pkg = install.packages_dir.join(PKG_FILENAME_060);
    fs::write(&staged_pkg, &nupkg).expect("pre-populate staged nupkg");

    let outcome = check_for_update_from(
        &server.base_url,
        Some(install.locator.clone()),
        Some(&public_key()),
    );
    assert!(
        matches!(outcome, UpdateCheckOutcome::UpdateAvailable(_)),
        "expected UpdateAvailable, got {outcome:?}"
    );

    let downloaded = download_update_with_locator(Some(install.locator.clone()), &mut |_, _| {})
        .expect("reuse existing staged package");
    assert_eq!(downloaded, staged_pkg);
    assert_eq!(
        server.nupkg_request_count(),
        0,
        "expected zero .nupkg HTTP fetches when package already exists in packages/"
    );

    wait_exit_then_apply_with_options(Some(install.locator.clone()), Some(0), false, &[])
        .expect("apply reused package");
    let _receipt = wait_for_receipt(&install.receipt_path, Duration::from_secs(15));

    let after = check_for_update_from(
        &server.base_url,
        Some(install.locator),
        Some(&public_key()),
    );
    assert!(
        matches!(after, UpdateCheckOutcome::UpToDate),
        "expected UpToDate after applying reused package, got {after:?}"
    );
}
