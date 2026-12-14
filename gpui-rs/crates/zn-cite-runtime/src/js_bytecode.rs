//! Authenticated binary cache files for desktop JavaScript engine artifacts (such as V8 startup
//! snapshots; see `v8_worker`).
//!
//! Files reach a run from, in order: (1) a file shipped next to the source (written at packaging
//! time by `zinc-gpui --precompile-js <vendor-dir>`), (2) the app cache folder (written on first
//! use), (3) the source itself. A file is only used when its header key matches: hash of the
//! source text(s) + engine id + crate version + target. Any problem (missing, truncated, corrupt,
//! wrong key, untrusted, rejected by the engine) silently moves to the next option; cached binary
//! files never make a run fail.
//!
//! Trust: a binary snapshot reader is not memory-safe on crafted input, so a file is only loaded
//! when it is *trusted*, not merely well-formed:
//! - it sits inside the app's own install folder (the executable's folder, or on macOS the
//!   bundle's `Contents/Resources`), as packaged by `bundle-standalone.*`; or
//! - it carries a valid HMAC-SHA256 tag made with this install's random secret
//!   (`js-cache.key` in the app config folder, readable only by the user). Cache files are
//!   tagged when written; an untrusted file dropped in another folder is ignored.
//!
//! File layout: `ZNQJSBC3` | key (16 ASCII hex) | payload length (u64 LE) | payload SHA-256 (32) |
//! HMAC-SHA256(secret, magic | key | length | payload) (32) | payload.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

const MAGIC: &[u8; 8] = b"ZNQJSBC3";
const KEY_LEN: usize = 16;
const DIGEST_LEN: usize = 32;
const LEN_AT: usize = 8 + KEY_LEN;
const SHA_AT: usize = LEN_AT + 8;
const MAC_AT: usize = SHA_AT + DIGEST_LEN;
const HEADER_LEN: usize = MAC_AT + DIGEST_LEN;
const SECRET_LEN: usize = 32;
/// Cache format binding identifier included in [`cache_key`].
const BINDING_ID: &str = "brimstone-0.1";

type HmacSha256 = Hmac<Sha256>;

/// Non-cryptographic hash, used only for cache keys and file names (never for trust).
pub fn fnv1a64(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &b in *part {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Cache key for cached artifacts built from `parts` (source texts, prelude, ...) on this target.
pub fn cache_key(parts: &[&[u8]]) -> String {
    let target = format!(
        "{}-{}-{}-{}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        usize::BITS,
        if cfg!(target_endian = "big") {
            "be"
        } else {
            "le"
        }
    );
    let mut all: Vec<&[u8]> = parts.to_vec();
    all.push(BINDING_ID.as_bytes());
    all.push(env!("CARGO_PKG_VERSION").as_bytes());
    all.push(target.as_bytes());
    format!("{:016x}", fnv1a64(&all))
}

/// Shipped bytecode sits next to its source: `x.js` -> `x.qbc`.
pub fn shipped_path(js: &Path) -> PathBuf {
    js.with_extension("qbc")
}

/// Folder for first-use bytecode caches (app config area, never the library folder).
/// `ZN_JS_CACHE_DIR` overrides it; `off`, `0` or empty disables the cache.
pub fn cache_dir() -> Option<PathBuf> {
    crate::styles::js_bytecode_cache_dir()
}

/// Compute canonical trusted bundle roots from an executable's parent directory.
///
/// Covers:
/// - `<exe_dir>` itself (standalone/portable installs)
/// - `<exe_dir>/../Resources` when `<exe_dir>` is `MacOS` (macOS `.app` bundle)
/// - Linux FHS install prefixes matching `styles.rs`:
///   `../share/zinc`, `../share/zinc-gpui`, `../lib/zinc`, `../lib/zinc-gpui`, `../lib/Zinc`
fn bundle_roots_for_exe_dir(exe_dir: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut push_canon = |path: PathBuf| {
        if let Ok(canon) = path.canonicalize() {
            if !roots.contains(&canon) {
                roots.push(canon);
            }
        }
    };
    let canonical_exe = exe_dir
        .canonicalize()
        .unwrap_or_else(|_| exe_dir.to_path_buf());
    if let Some(parent) = canonical_exe.parent() {
        if canonical_exe.file_name().is_some_and(|n| n == "MacOS") {
            push_canon(parent.join("Resources"));
        }
        for rel in [
            "share/zinc",
            "share/zinc-gpui",
            "lib/zinc",
            "lib/zinc-gpui",
            "lib/Zinc",
        ] {
            push_canon(parent.join(rel));
        }
    }
    if !roots.contains(&canonical_exe) {
        roots.push(canonical_exe);
    }
    roots
}

/// Folders whose bytecode is trusted without a MAC: the app's own install folder (canonical).
/// On macOS `.app/Contents/MacOS/<exe>` this also covers `.app/Contents/Resources`, and on
/// Linux FHS installs (`/usr/bin/zinc-gpui`) this covers `../share/zinc`, `../share/zinc-gpui`,
/// `../lib/zinc`, `../lib/zinc-gpui`, and `../lib/Zinc`.
pub fn app_bundle_roots() -> &'static [PathBuf] {
    static ROOTS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let Some(exe_dir) = std::env::current_exe()
            .ok()
            .and_then(|e| e.canonicalize().ok())
            .and_then(|e| e.parent().map(Path::to_path_buf))
        else {
            return Vec::new();
        };
        bundle_roots_for_exe_dir(&exe_dir)
    })
}

/// `true` when `path` (after resolving links) lies inside one of `roots`.
fn is_under_any(path: &Path, roots: &[PathBuf]) -> bool {
    match path.canonicalize() {
        Ok(real) => roots.iter().any(|r| real.starts_with(r)),
        Err(_) => false,
    }
}

/// This install's bytecode secret: read from (or created in) the app config folder with
/// user-only permissions. When that fails, a random per-process secret is used, so cache files
/// still work within this run and are simply rebuilt next time.
fn install_secret() -> &'static [u8; SECRET_LEN] {
    static SECRET: OnceLock<[u8; SECRET_LEN]> = OnceLock::new();
    SECRET.get_or_init(|| {
        load_or_create_secret(&crate::styles::js_bytecode_secret_path()).unwrap_or_else(|| {
            let mut s = [0u8; SECRET_LEN];
            if getrandom::fill(&mut s).is_err() {
                // No OS randomness: derive something unguessable-enough from process state; the
                // cache then only works inside this process anyway.
                let seed = format!("{:?}{:?}", std::time::SystemTime::now(), std::process::id());
                s.copy_from_slice(&Sha256::digest(seed.as_bytes()));
            }
            s
        })
    })
}

fn load_or_create_secret(path: &Path) -> Option<[u8; SECRET_LEN]> {
    let read = |p: &Path| -> Option<[u8; SECRET_LEN]> {
        let bytes = fs::read(p).ok()?;
        bytes.as_slice().try_into().ok()
    };
    if let Some(s) = read(path) {
        return Some(s);
    }
    let mut secret = [0u8; SECRET_LEN];
    getrandom::fill(&mut secret).ok()?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).ok()?;
    }
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    match opts.open(path) {
        Ok(mut f) => {
            if f.write_all(&secret).and_then(|_| f.sync_all()).is_err() {
                drop(f);
                let _ = fs::remove_file(path);
                return None;
            }
            Some(secret)
        }
        // Another process created it first: use theirs.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read(path),
        Err(_) => None,
    }
}

fn mac_for(secret: &[u8], key: &str, payload: &[u8]) -> HmacSha256 {
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(MAGIC);
    mac.update(key.as_bytes());
    mac.update(&(payload.len() as u64).to_le_bytes());
    mac.update(payload);
    mac
}

/// Read a bytecode file; returns the payload only when header, key, length and digest match
/// *and* the file is trusted (inside the app's install folder, or tagged with this install's
/// secret). See the module docs.
pub fn read_valid(path: &Path, key: &str) -> Option<Vec<u8>> {
    read_valid_with(path, key, install_secret(), app_bundle_roots())
}

/// [`read_valid`] with an explicit secret and trusted roots (tests).
pub fn read_valid_with(
    path: &Path,
    key: &str,
    secret: &[u8],
    trusted_roots: &[PathBuf],
) -> Option<Vec<u8>> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() <= HEADER_LEN || &bytes[..8] != MAGIC || &bytes[8..LEN_AT] != key.as_bytes() {
        return None;
    }
    let len = u64::from_le_bytes(bytes[LEN_AT..SHA_AT].try_into().ok()?);
    let payload = &bytes[HEADER_LEN..];
    if payload.len() as u64 != len || Sha256::digest(payload).as_slice() != &bytes[SHA_AT..MAC_AT] {
        return None;
    }
    let mac_ok = mac_for(secret, key, payload)
        .verify_slice(&bytes[MAC_AT..HEADER_LEN])
        .is_ok();
    if !mac_ok && !is_under_any(path, trusted_roots) {
        log::debug!("ignoring untrusted bytecode file {}", path.display());
        return None;
    }
    Some(payload.to_vec())
}

/// Write a bytecode file atomically (temp file in the same folder, then rename), tagged with
/// this install's secret.
pub fn write_file_atomic(final_path: &Path, key: &str, payload: &[u8]) -> std::io::Result<()> {
    write_file_atomic_with(final_path, key, payload, install_secret())
}

/// [`write_file_atomic`] with an explicit secret (tests).
pub fn write_file_atomic_with(
    final_path: &Path,
    key: &str,
    payload: &[u8],
    secret: &[u8],
) -> std::io::Result<()> {
    if key.len() != KEY_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "bytecode key must be 16 characters",
        ));
    }
    let dir = final_path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.{}.{}.tmp",
        final_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("js"),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let tag = mac_for(secret, key, payload).finalize().into_bytes();
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(MAGIC)?;
        f.write_all(key.as_bytes())?;
        f.write_all(&(payload.len() as u64).to_le_bytes())?;
        f.write_all(&Sha256::digest(payload))?;
        f.write_all(&tag)?;
        f.write_all(payload)?;
        f.sync_all()?;
        fs::rename(&tmp, final_path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "zn-js-bytecode-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    const KEY: &str = "0123456789abcdef";

    #[test]
    fn tagged_file_round_trips() {
        let dir = tmp_dir("roundtrip");
        let f = dir.join("a.qbc");
        write_file_atomic_with(&f, KEY, b"payload", b"secret-a").unwrap();
        assert_eq!(
            read_valid_with(&f, KEY, b"secret-a", &[]).as_deref(),
            Some(&b"payload"[..])
        );
        assert!(read_valid_with(&f, "fedcba9876543210", b"secret-a", &[]).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_tagged_with_another_secret_is_ignored_outside_the_bundle() {
        let dir = tmp_dir("foreign");
        let f = dir.join("translator.qbc");
        // Well-formed (correct key, length and digest) but made elsewhere: e.g. dropped next to
        // a translator in a downloaded or shared folder.
        write_file_atomic_with(&f, KEY, b"evil", b"attacker").unwrap();
        assert!(read_valid_with(&f, KEY, b"this-install", &[]).is_none());
        // The same file inside the app's install folder is trusted (shipped bytecode).
        let root = dir.canonicalize().unwrap();
        assert!(read_valid_with(&f, KEY, b"this-install", &[root]).is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tampered_payload_or_tag_is_ignored() {
        let dir = tmp_dir("tamper");
        let f = dir.join("c.qbc");
        write_file_atomic_with(&f, KEY, b"good payload", b"s").unwrap();
        let orig = fs::read(&f).unwrap();

        // Flip a payload byte and fix up the SHA-256 so only the MAC can catch it.
        let mut bytes = orig.clone();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        let digest = Sha256::digest(&bytes[HEADER_LEN..]);
        bytes[SHA_AT..MAC_AT].copy_from_slice(&digest);
        fs::write(&f, &bytes).unwrap();
        assert!(read_valid_with(&f, KEY, b"s", &[]).is_none());

        // Corrupt the tag itself.
        let mut bytes = orig.clone();
        bytes[MAC_AT] ^= 0xff;
        fs::write(&f, &bytes).unwrap();
        assert!(read_valid_with(&f, KEY, b"s", &[]).is_none());

        // Old-format (FNV checksum only) files are not accepted.
        let mut bytes = orig;
        bytes[..8].copy_from_slice(b"ZNQJSBC2");
        fs::write(&f, &bytes).unwrap();
        assert!(read_valid_with(&f, KEY, b"s", &[]).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundle_trust_needs_the_real_path_inside_the_root() {
        let bundle = tmp_dir("bundle");
        let outside = tmp_dir("outside");
        let f = outside.join("x.qbc");
        write_file_atomic_with(&f, KEY, b"p", b"elsewhere").unwrap();
        let root = bundle.canonicalize().unwrap();
        assert!(read_valid_with(&f, KEY, b"mine", std::slice::from_ref(&root)).is_none());
        // A `..` path that only looks like it is inside the bundle does not count.
        let sneaky = bundle
            .join("..")
            .join(outside.file_name().unwrap())
            .join("x.qbc");
        assert!(read_valid_with(&sneaky, KEY, b"mine", &[root]).is_none());
        let _ = fs::remove_dir_all(&bundle);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn secret_file_is_created_once_with_user_only_permissions() {
        let dir = tmp_dir("secret");
        let path = dir.join("sub").join("js-cache.key");
        let a = load_or_create_secret(&path).unwrap();
        let b = load_or_create_secret(&path).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, [0u8; SECRET_LEN]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "secret must not be readable by others");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_bundle_roots_trusts_linux_fhs_and_macos_bundle_prefixes() {
        let prefix = tmp_dir("fhs");
        let bin_dir = prefix.join("bin");
        let share_zinc = prefix.join("share").join("zinc");
        let share_zinc_gpui = prefix.join("share").join("zinc-gpui");
        let lib_zinc = prefix.join("lib").join("zinc");
        let lib_zinc_gpui = prefix.join("lib").join("zinc-gpui");
        let untrusted_dir = prefix.join("share").join("other");
        for d in [
            &bin_dir,
            &share_zinc,
            &share_zinc_gpui,
            &lib_zinc,
            &lib_zinc_gpui,
            &untrusted_dir,
        ] {
            fs::create_dir_all(d).unwrap();
        }

        let roots = bundle_roots_for_exe_dir(&bin_dir);
        for expected in [
            &bin_dir,
            &share_zinc,
            &share_zinc_gpui,
            &lib_zinc,
            &lib_zinc_gpui,
        ] {
            let canon = expected.canonicalize().unwrap();
            assert!(
                roots.contains(&canon),
                "expected FHS root {} in {:?}",
                canon.display(),
                roots
            );
        }

        // Shipped bytecode under an FHS vendor folder is trusted even with a different secret.
        let shipped = share_zinc
            .join("vendor")
            .join("citeproc")
            .join("citeproc_commonjs.qbc");
        write_file_atomic_with(&shipped, KEY, b"packaged-bc", b"build-machine-secret").unwrap();
        assert_eq!(
            read_valid_with(&shipped, KEY, b"user-install-secret", &roots).as_deref(),
            Some(&b"packaged-bc"[..])
        );

        // An untrusted sibling folder under `share/` is NOT trusted.
        let evil = untrusted_dir.join("evil.qbc");
        write_file_atomic_with(&evil, KEY, b"evil-bc", b"attacker").unwrap();
        assert!(read_valid_with(&evil, KEY, b"user-install-secret", &roots).is_none());

        // Separate prefix for `../lib/Zinc` so case-insensitive filesystems test it distinctly too.
        let prefix_cap = tmp_dir("fhs-cap");
        let bin_cap = prefix_cap.join("bin");
        let lib_cap = prefix_cap.join("lib").join("Zinc");
        fs::create_dir_all(&bin_cap).unwrap();
        fs::create_dir_all(&lib_cap).unwrap();
        let cap_roots = bundle_roots_for_exe_dir(&bin_cap);
        assert!(cap_roots.contains(&lib_cap.canonicalize().unwrap()));

        // macOS bundle layout (`Contents/MacOS` -> `Contents/Resources`) remains trusted.
        let mac_prefix = tmp_dir("macos");
        let macos_bin = mac_prefix.join("Contents").join("MacOS");
        let macos_res = mac_prefix.join("Contents").join("Resources");
        fs::create_dir_all(&macos_bin).unwrap();
        fs::create_dir_all(&macos_res).unwrap();
        let mac_roots = bundle_roots_for_exe_dir(&macos_bin);
        assert!(mac_roots.contains(&macos_res.canonicalize().unwrap()));

        let _ = fs::remove_dir_all(&prefix);
        let _ = fs::remove_dir_all(&prefix_cap);
        let _ = fs::remove_dir_all(&mac_prefix);
    }
}
