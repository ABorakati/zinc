//! Browser (`wasm32`) host for document citation sessions: calls `globalThis.__znSession`, which
//! the page's `citeproc-web.js` defines (it appends `js/citeproc_session.js`). A page built
//! before sessions existed lacks it; the runtime then keeps Rust-side sessions that re-format
//! the whole document (see `cite_session`).

use anyhow::{Result, anyhow};
use std::sync::OnceLock;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = globalThis, js_name = __znSession, catch)]
    fn js_session(op: &str, args_json: &str) -> std::result::Result<String, JsValue>;
}

pub(crate) fn session_present() -> bool {
    static PRESENT: OnceLock<bool> = OnceLock::new();
    *PRESENT.get_or_init(|| {
        js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("__znSession"))
            .map(|v| v.is_function())
            .unwrap_or(false)
    })
}

pub(crate) fn call(op: &str, args_json: &str) -> Result<String> {
    js_session(op, args_json).map_err(|err| {
        let msg = err
            .dyn_ref::<js_sys::Error>()
            .map(|e| String::from(e.message()))
            .or_else(|| err.as_string())
            .unwrap_or_else(|| "unknown JavaScript error".to_owned());
        anyhow!("{msg}")
    })
}
