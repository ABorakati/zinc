//! JavaScript glue shared by every `citeproc-js` host: the desktop worker (Brimstone / V8) and
//! the browser edition (page JS engine). Both hosts load the same wrapper and the same helpers, so
//! both editions format identically.

use serde::Deserialize;

/// Opens a function scope that provides `module`/`exports` for `citeproc_commonjs.js` and hides
/// any native `DOMParser` so citeproc-js uses its own XML parser everywhere.
pub const CITEPROC_WRAP_HEAD_JS: &str = include_str!("../js/citeproc_wrap_head.js");
/// Closes the scope opened by [`CITEPROC_WRAP_HEAD_JS`] and publishes `globalThis.CSL`.
pub const CITEPROC_WRAP_TAIL_JS: &str = include_str!("../js/citeproc_wrap_tail.js");
/// Engine cache plus `globalThis.__znFormatItems` / `globalThis.__znFormatDocument`.
pub const CITEPROC_HELPERS_JS: &str = include_str!("../js/citeproc_helpers.js");

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct JsFormatOutput {
    pub citations: Vec<String>,
    pub bibliography: String,
}
