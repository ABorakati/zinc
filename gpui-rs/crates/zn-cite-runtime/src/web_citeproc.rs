//! Browser (`wasm32`) host for `citeproc-js`: calls the shared JS glue
//! (`js/citeproc_helpers.js`, installed by the page as `globalThis.__znFormatItems` and
//! `globalThis.__znFormatDocument`) through wasm-bindgen. citeproc-js is synchronous, so every
//! call is a plain synchronous JS call in the page's own engine.

use anyhow::{Result, anyhow};
use std::sync::OnceLock;
use wasm_bindgen::prelude::*;

use crate::citeproc_js::JsFormatOutput;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = globalThis, js_name = __znFormatItems, catch)]
    fn js_format_items(
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        mode: &str,
        output_format: &str,
    ) -> std::result::Result<String, JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, js_name = __znFormatDocument, catch)]
    fn js_format_document(
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        clusters_json: &str,
        output_format: &str,
    ) -> std::result::Result<String, JsValue>;
}

fn global_fn_present(name: &str) -> bool {
    js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str(name))
        .map(|v| v.is_function())
        .unwrap_or(false)
}

/// `true` when the page loaded `citeproc-web.js` (citeproc-js plus the shared glue). Detected
/// once and cached; the page script runs before the wasm module starts.
pub(crate) fn glue_present() -> bool {
    static PRESENT: OnceLock<bool> = OnceLock::new();
    *PRESENT.get_or_init(|| {
        let ok = global_fn_present("__znFormatItems") && global_fn_present("__znFormatDocument");
        if ok {
            log::info!("citeproc-js glue found in the page; using citeproc-js for citations");
        } else {
            log::info!("citeproc-js glue not found in the page; citations will use citeproc-rs");
        }
        ok
    })
}

fn js_err(what: &str, err: JsValue) -> anyhow::Error {
    let msg = err
        .dyn_ref::<js_sys::Error>()
        .map(|e| String::from(e.message()))
        .or_else(|| err.as_string())
        .unwrap_or_else(|| "unknown JavaScript error".to_owned());
    anyhow!("{what} threw: {msg}")
}

fn parse(raw: &str) -> Result<JsFormatOutput> {
    serde_json::from_str(raw).map_err(|e| anyhow!("invalid citeproc-js output: {e}"))
}

pub(crate) fn format_items(
    style_xml: &str,
    locale_xml: &str,
    items_json: &str,
    mode: &str,
    output_format: &str,
) -> Result<JsFormatOutput> {
    let raw = js_format_items(style_xml, locale_xml, items_json, mode, output_format)
        .map_err(|e| js_err("__znFormatItems", e))?;
    parse(&raw)
}

pub(crate) fn format_document(
    style_xml: &str,
    locale_xml: &str,
    items_json: &str,
    clusters_json: &str,
    output_format: &str,
) -> Result<JsFormatOutput> {
    let raw = js_format_document(
        style_xml,
        locale_xml,
        items_json,
        clusters_json,
        output_format,
    )
    .map_err(|e| js_err("__znFormatDocument", e))?;
    parse(&raw)
}
