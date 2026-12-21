//! Desktop host wrapping the Static Hermes (`zinc-citeproc-worker`) NDJSON v1 sidecar worker.

use std::path::Path;
use std::time::Duration;

use anyhow::{Result, anyhow};

use crate::CiteJsBackend;
use crate::citeproc_js::JsFormatOutput;
use crate::shermes_worker::ShermesWorker;

impl CiteJsBackend {
    /// Engine chosen by `ZN_CITE_JS_ENGINE` (`shermes` / `static-hermes` / `hermes`), defaulting
    /// to [`Self::StaticHermes`].
    pub fn from_env() -> Self {
        match std::env::var("ZN_CITE_JS_ENGINE")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            Ok("shermes" | "static-hermes" | "hermes") => Self::StaticHermes,
            _ => Self::default_for_build(),
        }
    }

    /// Default desktop backend (`StaticHermes`).
    pub fn default_for_build() -> Self {
        Self::StaticHermes
    }

    /// Whether this build supports the engine.
    pub fn is_built_in(self) -> bool {
        match self {
            Self::StaticHermes => true,
        }
    }

    /// Every engine this build can run.
    pub fn built_in() -> Vec<Self> {
        vec![Self::StaticHermes]
    }
}

/// A running citeproc-js worker hosted by Static Hermes (`zinc-citeproc-worker`).
pub(crate) struct CiteprocHost {
    worker: ShermesWorker,
}

impl CiteprocHost {
    /// Start the Static Hermes sidecar worker at `worker_path`.
    pub fn spawn(worker_path: &Path, _backend: CiteJsBackend, timeout: Duration) -> Result<Self> {
        Ok(Self {
            worker: ShermesWorker::spawn(worker_path, timeout)?,
        })
    }

    /// Wrap an already-constructed worker (tests using in-process transport pipes).
    #[cfg(test)]
    pub(crate) fn from_worker_for_test(worker: ShermesWorker) -> Self {
        Self { worker }
    }

    /// Whether the worker still serves requests; a dead worker is replaced by the runtime.
    pub fn is_alive(&self) -> bool {
        self.worker.is_alive()
    }

    pub fn backend(&self) -> CiteJsBackend {
        CiteJsBackend::StaticHermes
    }

    pub fn format_items(
        &self,
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        mode: &str,
        output_format: &str,
    ) -> Result<JsFormatOutput> {
        self.worker
            .format_items(style_xml, locale_xml, items_json, mode, output_format)
    }

    pub fn format_document(
        &self,
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        clusters_json: &str,
        output_format: &str,
    ) -> Result<JsFormatOutput> {
        self.worker
            .format_document(style_xml, locale_xml, items_json, clusters_json, output_format)
    }

    pub fn prewarm(&self, style_xml: &str, locale_xml: &str) -> Result<()> {
        self.worker.prewarm(style_xml, locale_xml)
    }

    /// Run a document-session operation (`__znSession`).
    pub fn session_call(&self, op: &str, args_json: String) -> Result<String> {
        self.worker.session_call(op, args_json)
    }

    /// Stop the worker cleanly and wait for it to exit (tests: simulate a dead worker).
    #[cfg(test)]
    pub fn shut_down_for_test(&self) {
        self.worker.shut_down_for_test();
    }

    #[cfg(test)]
    pub fn engine_builds(&self) -> u64 {
        self.worker.engine_builds()
    }

    #[allow(dead_code)]
    pub fn locale_compare(
        &self,
        a: &str,
        b: &str,
        locales: Option<serde_json::Value>,
        options: Option<serde_json::Value>,
    ) -> Result<i32> {
        self.worker.locale_compare(a, b, locales, options)
    }
}

/// Packaging hook retained for callers; Static Hermes compiles citeproc-js ahead of time.
pub fn precompile_citeproc_files(_path: &Path) -> Result<String> {
    Ok(String::new())
}

/// Legacy bytecode compilation entry point; Static Hermes compiles citeproc-js ahead of time.
pub fn compile_bytecode_cache(_js_source: &str) -> Result<Vec<u8>> {
    Err(anyhow!(
        "bytecode compilation is not supported: Static Hermes compiles citeproc-js ahead of time"
    ))
}
