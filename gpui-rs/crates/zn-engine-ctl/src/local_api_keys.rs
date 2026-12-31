//! Keys with which other programs may change the library over Zotero's local API (`/api/users/*`
//! and `/api/groups/*`), as in Zotero 10: a program asks with `POST /api/local/authorize`, the
//! person allows one change or every change, and the program sends the key with its writes.
//!
//! They have nothing to do with Zinc's own access token (`local_auth`), and neither is accepted
//! where the other is needed. A key for every change is saved as a hash in
//! `<settings_dir>/local-api-keys.json`; a key for one change stays in memory and ends with the
//! program. Every use reads the file, so a key that was removed stops at once, also in a
//! background service next to the window.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use zn_base::util::library_location::settings_dir;
use zn_base::util::platform_dirs::DirInput;
use zn_base::util::sha256::sha256_hex;

use crate::local_auth::{generate_token, write_owner_only_atomic};

const FILE: &str = "local-api-keys.json";
/// As in Zotero. Hexadecimal, so 128 random bits.
const KEY_CHARS: usize = 32;

/// A program that may change the library without asking again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllowedProgram {
    pub id: String,
    /// What it called itself when it asked.
    pub program: String,
    /// The browser extension it said it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// ISO time, UTC.
    pub allowed_at: String,
    /// SHA-256 of the key. The key is random, so it cannot be guessed from this.
    key_hash: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    keys: Vec<AllowedProgram>,
}

/// The keys of this user. Every Zinc process has its own instance and shares the file.
#[derive(Default)]
pub struct LocalApiKeys {
    file: OnceLock<PathBuf>,
    /// Hashes of the keys that are good for one change.
    single_use: Mutex<Vec<String>>,
    revision: AtomicU64,
}

impl LocalApiKeys {
    /// Saves the keys in `file` instead of the settings folder. Only before their first use.
    pub fn keep_in(&self, file: PathBuf) {
        let _ = self.file.set(file);
    }

    fn file(&self) -> &Path {
        self.file
            .get_or_init(|| PathBuf::from(settings_dir(&DirInput::default())).join(FILE))
    }

    fn read(&self) -> Vec<AllowedProgram> {
        let text = match std::fs::read_to_string(self.file()) {
            Ok(text) => text,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("zn-engine-ctl: could not read {FILE}: {err}");
                }
                return Vec::new();
            }
        };
        match serde_json::from_str::<Saved>(&text) {
            Ok(saved) => saved.keys,
            Err(err) => {
                log::warn!("zn-engine-ctl: {FILE} is damaged, so no key in it counts: {err}");
                Vec::new()
            }
        }
    }

    /// Changes the saved keys while no other Zinc process does.
    fn edit(&self, change: impl FnOnce(&mut Vec<AllowedProgram>)) -> anyhow::Result<()> {
        let file = self.file();
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let lock: File = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(file.with_extension("lock"))?;
        lock.lock()?; // until `lock` is dropped
        let mut keys = self.read();
        change(&mut keys);
        write_owner_only_atomic(file, &serde_json::to_vec_pretty(&Saved { keys })?)
            .with_context(|| format!("could not save {}", file.display()))?;
        self.revision.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Changes whenever this process saved or removed a key.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// A new key for the program that calls itself `program`: for one change, or for `every` one.
    pub fn issue(&self, program: &str, origin: Option<&str>, every: bool) -> anyhow::Result<String> {
        let mut key = generate_token()?;
        key.truncate(KEY_CHARS);
        let key_hash = sha256_hex(key.as_bytes());
        if every {
            let mut id = generate_token()?;
            id.truncate(16);
            self.edit(|keys| {
                keys.push(AllowedProgram {
                    id,
                    program: program.to_owned(),
                    origin: origin.map(str::to_owned),
                    allowed_at: zn_base::util::format_iso_utc(now_ms()),
                    key_hash,
                });
            })?;
        } else {
            self.single_use().push(key_hash);
        }
        Ok(key)
    }

    /// Whether `key` allows a change now. A key for one change is used up by this.
    pub fn accept(&self, key: &str) -> bool {
        let hash = sha256_hex(key.as_bytes());
        let mut single_use = self.single_use();
        if let Some(at) = single_use.iter().position(|known| *known == hash) {
            single_use.swap_remove(at);
            return true;
        }
        drop(single_use);
        self.read().iter().any(|known| known.key_hash == hash)
    }

    /// The programs that may change the library without asking again, oldest first.
    pub fn programs(&self) -> Vec<AllowedProgram> {
        self.read()
    }

    /// Ends the permission `id`: its key stops working at once.
    pub fn remove(&self, id: &str) -> anyhow::Result<()> {
        self.edit(|keys| keys.retain(|known| known.id != id))
    }

    fn single_use(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.single_use.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use super::*;

    struct TestFile(PathBuf);

    impl TestFile {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("zn-keys-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir.join("keys.json"))
        }
        fn keys(&self) -> LocalApiKeys {
            let keys = LocalApiKeys::default();
            keys.keep_in(self.0.clone());
            keys
        }
    }

    impl Drop for TestFile {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    #[test]
    fn a_lasting_key_works_in_every_process_until_it_is_removed_and_is_not_in_the_file() {
        let file = TestFile::new("lasting");
        let window = file.keys();
        let service = file.keys();
        let key = service.issue("Notes Tool", None, true).unwrap();
        let other = service.issue("Notes Tool", Some("chrome-extension://abc"), true).unwrap();
        assert_eq!(key.len(), 32);
        assert!(key.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert!(window.accept(&key) && window.accept(&key) && window.accept(&other));

        let saved = std::fs::read_to_string(&file.0).unwrap();
        assert!(!saved.contains(&key) && saved.contains("Notes Tool"), "{saved}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&file.0).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let programs = window.programs();
        assert_eq!(programs.len(), 2);
        // The hash in the file, or the id, is no key.
        for wrong in ["", &programs[0].id, &programs[0].key_hash, &key[..31], &key.to_uppercase()] {
            assert!(!window.accept(wrong), "{wrong}");
        }
        window.remove(&programs[0].id).unwrap();
        assert!(!service.accept(&key), "removed in the window, refused by the service");
        assert!(service.accept(&other));
    }

    #[test]
    fn a_key_for_one_change_works_once_also_for_many_at_the_same_time() {
        let file = TestFile::new("once");
        let keys = Arc::new(file.keys());
        for _ in 0..50 {
            let key = keys.issue("Tool", None, false).unwrap();
            let accepted = AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| accepted.fetch_add(usize::from(keys.accept(&key)), Ordering::SeqCst));
                }
            });
            assert_eq!(accepted.into_inner(), 1);
        }
        assert!(keys.programs().is_empty());
        assert!(!file.0.exists(), "nothing is saved");
    }

    #[test]
    fn a_damaged_file_allows_nothing_and_does_not_stop_a_new_permission() {
        let file = TestFile::new("damaged");
        std::fs::create_dir_all(file.0.parent().unwrap()).unwrap();
        std::fs::write(&file.0, "{\"keys\": [{\"id\"").unwrap();
        let keys = file.keys();
        assert!(!keys.accept("") && keys.programs().is_empty());
        let key = keys.issue("Tool", None, true).unwrap();
        assert!(keys.accept(&key));
    }

    #[test]
    fn permissions_given_at_the_same_time_are_all_kept() {
        let file = TestFile::new("parallel");
        std::thread::scope(|scope| {
            for n in 0..8 {
                let keys = file.keys();
                scope.spawn(move || keys.issue(&format!("Tool {n}"), None, true).unwrap());
            }
        });
        assert_eq!(file.keys().programs().len(), 8);
    }
}
