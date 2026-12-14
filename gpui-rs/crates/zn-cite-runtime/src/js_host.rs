//! Desktop JavaScript engine hosting citeproc-js: V8 (cargo feature `v8`, the default for the
//! app) or pure-Rust Brimstone (`brimstone_core`). Both run the same glue on a dedicated worker
//! thread and format identically; `ZN_CITE_JS_ENGINE=brimstone` (or `quickjs` / `v8`) picks one,
//! and Brimstone takes over if V8 cannot start.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;

use crate::CiteJsBackend;
use crate::citeproc_js::JsFormatOutput;
use crate::quickjs_worker::CiteprocWorker;
#[cfg(feature = "v8")]
use crate::v8_worker::V8Worker;

impl CiteJsBackend {
    /// Engine chosen by `ZN_CITE_JS_ENGINE` (`v8` / `brimstone` / `quickjs`), else V8 when built in.
    pub fn from_env() -> Self {
        match std::env::var("ZN_CITE_JS_ENGINE")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            Ok("brimstone" | "quickjs" | "qjs") => Self::QuickJs,
            Ok("v8") if Self::V8.is_built_in() => Self::V8,
            _ => Self::default_for_build(),
        }
    }

    /// V8 when this build includes it, else Brimstone.
    pub fn default_for_build() -> Self {
        if Self::V8.is_built_in() {
            Self::V8
        } else {
            Self::QuickJs
        }
    }

    /// Whether this build can run the engine (V8 needs the `v8` cargo feature).
    pub fn is_built_in(self) -> bool {
        match self {
            Self::QuickJs => true,
            Self::V8 => cfg!(feature = "v8"),
        }
    }

    /// Every engine this build can run.
    pub fn built_in() -> Vec<Self> {
        [Self::V8, Self::QuickJs]
            .into_iter()
            .filter(|b| b.is_built_in())
            .collect()
    }
}

/// A running citeproc-js worker on one of the engines.
pub(crate) enum CiteprocHost {
    QuickJs(CiteprocWorker),
    #[cfg(feature = "v8")]
    V8(V8Worker),
}

impl CiteprocHost {
    /// Start the worker for `backend`; if V8 fails to start, QuickJS is used instead.
    /// `v8_warm`: style/locale XML pairs whose engines a V8 cache snapshot should hold.
    /// `timeout`: how long one request may run before it is stopped.
    pub fn spawn(
        citeproc_js_path: &Path,
        backend: CiteJsBackend,
        v8_warm: Vec<(String, String)>,
        timeout: Duration,
    ) -> Result<Self> {
        #[cfg(feature = "v8")]
        if backend == CiteJsBackend::V8 {
            match V8Worker::spawn(citeproc_js_path, v8_warm, timeout) {
                Ok(worker) => return Ok(Self::V8(worker)),
                Err(err) => log::warn!(
                    "citeproc-js could not start on V8 ({err:#}); using Brimstone instead"
                ),
            }
        }
        #[cfg(not(feature = "v8"))]
        let _ = (backend, v8_warm);
        CiteprocWorker::spawn(citeproc_js_path, timeout).map(Self::QuickJs)
    }

    /// Whether the worker still serves requests (its thread runs and is not stuck); a dead
    /// worker is replaced by the runtime.
    pub fn is_alive(&self) -> bool {
        match self {
            Self::QuickJs(w) => w.is_alive(),
            #[cfg(feature = "v8")]
            Self::V8(w) => w.is_alive(),
        }
    }

    pub fn backend(&self) -> CiteJsBackend {
        match self {
            Self::QuickJs(_) => CiteJsBackend::QuickJs,
            #[cfg(feature = "v8")]
            Self::V8(_) => CiteJsBackend::V8,
        }
    }

    pub fn format_items(
        &self,
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        mode: &str,
        output_format: &str,
    ) -> Result<JsFormatOutput> {
        match self {
            Self::QuickJs(w) => {
                w.format_items(style_xml, locale_xml, items_json, mode, output_format)
            }
            #[cfg(feature = "v8")]
            Self::V8(w) => w.format_items(style_xml, locale_xml, items_json, mode, output_format),
        }
    }

    pub fn format_document(
        &self,
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        clusters_json: &str,
        output_format: &str,
    ) -> Result<JsFormatOutput> {
        match self {
            Self::QuickJs(w) => w.format_document(
                style_xml,
                locale_xml,
                items_json,
                clusters_json,
                output_format,
            ),
            #[cfg(feature = "v8")]
            Self::V8(w) => w.format_document(
                style_xml,
                locale_xml,
                items_json,
                clusters_json,
                output_format,
            ),
        }
    }

    pub fn prewarm(&self, style_xml: &str, locale_xml: &str) -> Result<()> {
        match self {
            Self::QuickJs(w) => w.prewarm(style_xml, locale_xml),
            #[cfg(feature = "v8")]
            Self::V8(w) => w.prewarm(style_xml, locale_xml),
        }
    }

    /// Run a document-session operation (`__znSession`).
    pub fn session_call(&self, op: &str, args_json: String) -> Result<String> {
        match self {
            Self::QuickJs(w) => crate::cite_session_qjs::call(w, op, args_json),
            #[cfg(feature = "v8")]
            Self::V8(w) => crate::cite_session_v8::call(w, op, args_json),
        }
    }

    /// Stop the worker thread and wait for it to exit (tests: simulate a dead worker).
    #[cfg(test)]
    pub fn shut_down_for_test(&self) {
        match self {
            Self::QuickJs(w) => w.shut_down_for_test(),
            #[cfg(feature = "v8")]
            Self::V8(w) => w.shut_down_for_test(),
        }
    }

    /// Change the per-request time limit (tests).
    #[cfg(test)]
    pub fn set_timeout_for_test(&self, timeout: Duration) {
        match self {
            Self::QuickJs(w) => w.set_timeout_for_test(timeout),
            #[cfg(feature = "v8")]
            Self::V8(w) => w.set_timeout_for_test(timeout),
        }
    }

    /// Evaluate a global script on the worker (tests).
    #[cfg(test)]
    pub fn eval_for_test(&self, js: &'static str) -> Result<()> {
        match self {
            Self::QuickJs(w) => w.run(move |cx, _heap| {
                crate::quickjs_worker::eval_script(cx, "test.js", js)
                    .map_err(|e| anyhow::anyhow!("test script failed: {e}"))
            })?,
            #[cfg(feature = "v8")]
            Self::V8(w) => w.run(move |e| e.eval(js, "test.js"))?,
        }
    }

    #[cfg(test)]
    pub fn engine_builds(&self) -> u64 {
        match self {
            Self::QuickJs(w) => w.engine_builds(),
            #[cfg(feature = "v8")]
            Self::V8(w) => w.engine_builds(),
        }
    }
}

/// Packaging: write every precompiled form of citeproc-js this build uses next to
/// `citeproc_js_path` (with V8, the startup snapshot `*.v8snap`; Brimstone loads source directly).
/// Returns one summary line per file.
pub fn precompile_citeproc_files(citeproc_js_path: &Path) -> Result<String> {
    #[cfg_attr(not(feature = "v8"), allow(unused_mut))]
    let mut summary = String::new();
    #[cfg(feature = "v8")]
    {
        let snap = crate::v8_worker::shipped_snapshot_path(citeproc_js_path);
        let n = crate::v8_worker::write_shipped_snapshot(citeproc_js_path, &snap)?;
        summary.push_str(&format!(
            "citeproc (V8 snapshot): {} ({n} bytes)\n",
            snap.display()
        ));
    }
    #[cfg(not(feature = "v8"))]
    {
        let _ = citeproc_js_path;
    }
    Ok(summary)
}
