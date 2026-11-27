//! Storage for the zotero.org API key (never in SQLite, logs, or API responses).
//!
//! Ported from `core/src/websync/keystore.ts`.

use std::sync::{Arc, Mutex, OnceLock};

use zn_base::error::CoreResult;

pub const KEYSTORE_SERVICE: &str = "zotero-next";
pub const KEYSTORE_NAME: &str = "zotero-api-key";

pub trait KeyStore: Send + Sync {
    fn get(&self) -> CoreResult<Option<String>>;
    fn set(&self, key: &str) -> CoreResult<()>;
    fn delete(&self) -> CoreResult<()>;
}

/// In-memory key store for tests and embedded/ephemeral environments.
#[derive(Debug, Default)]
pub struct MemoryKeyStore {
    value: Mutex<Option<String>>,
}

impl MemoryKeyStore {
    pub fn new(value: Option<String>) -> Self {
        Self {
            value: Mutex::new(value),
        }
    }

    pub fn value(&self) -> Option<String> {
        self.value.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl KeyStore for MemoryKeyStore {
    fn get(&self) -> CoreResult<Option<String>> {
        Ok(self.value())
    }

    fn set(&self, key: &str) -> CoreResult<()> {
        *self.value.lock().unwrap_or_else(|e| e.into_inner()) = Some(key.to_owned());
        Ok(())
    }

    fn delete(&self) -> CoreResult<()> {
        *self.value.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }
}

/// Closure-backed key store for bridging host keychains (`Bun.secrets`, `chrome.storage`, etc.).
pub struct CallbackKeyStore {
    on_get: Box<dyn Fn() -> CoreResult<Option<String>> + Send + Sync>,
    on_set: Box<dyn Fn(&str) -> CoreResult<()> + Send + Sync>,
    on_delete: Box<dyn Fn() -> CoreResult<()> + Send + Sync>,
}

impl CallbackKeyStore {
    pub fn new(
        on_get: impl Fn() -> CoreResult<Option<String>> + Send + Sync + 'static,
        on_set: impl Fn(&str) -> CoreResult<()> + Send + Sync + 'static,
        on_delete: impl Fn() -> CoreResult<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            on_get: Box::new(on_get),
            on_set: Box::new(on_set),
            on_delete: Box::new(on_delete),
        }
    }
}

impl KeyStore for CallbackKeyStore {
    fn get(&self) -> CoreResult<Option<String>> {
        (self.on_get)()
    }

    fn set(&self, key: &str) -> CoreResult<()> {
        (self.on_set)(key)
    }

    fn delete(&self) -> CoreResult<()> {
        (self.on_delete)()
    }
}

static DEFAULT_KEY_STORE: OnceLock<Mutex<Arc<dyn KeyStore>>> = OnceLock::new();

fn default_slot() -> &'static Mutex<Arc<dyn KeyStore>> {
    DEFAULT_KEY_STORE.get_or_init(|| Mutex::new(Arc::new(MemoryKeyStore::default())))
}

/// Replace the process-wide default key store used when `WebSyncOptions.key_store` is not provided.
pub fn set_default_key_store(ks: Arc<dyn KeyStore>) {
    *default_slot().lock().unwrap_or_else(|e| e.into_inner()) = ks;
}

pub fn get_default_key_store() -> Arc<dyn KeyStore> {
    default_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_keystore_crud() {
        let ks = MemoryKeyStore::new(None);
        assert_eq!(ks.get().unwrap(), None);
        ks.set("secret-1").unwrap();
        assert_eq!(ks.get().unwrap().as_deref(), Some("secret-1"));
        ks.delete().unwrap();
        assert_eq!(ks.get().unwrap(), None);
    }

    #[test]
    fn callback_keystore_forwards_calls() {
        let inner = Arc::new(MemoryKeyStore::new(Some("init".into())));
        let g = Arc::clone(&inner);
        let s = Arc::clone(&inner);
        let d = Arc::clone(&inner);
        let cb = CallbackKeyStore::new(
            move || g.get(),
            move |k| s.set(k),
            move || d.delete(),
        );
        assert_eq!(cb.get().unwrap().as_deref(), Some("init"));
        cb.set("next").unwrap();
        assert_eq!(inner.value().as_deref(), Some("next"));
        cb.delete().unwrap();
        assert_eq!(inner.value(), None);
    }
}
