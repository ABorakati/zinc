//! Persistent warm QuickJS-NG (`rquickjs` 0.9) background worker running `citeproc-js`.

use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{self, Sender};
use std::thread;

use anyhow::{Context as _, Result, anyhow};
use rquickjs::{CatchResultExt, Context, Function, Module, Runtime, context::EvalOptions};
use serde::Deserialize;

const WORKER_THREAD_STACK_BYTES: usize = 16 * 1024 * 1024;
const QJS_MAX_STACK_BYTES: usize = 8 * 1024 * 1024;
const QJS_MEMORY_LIMIT_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct JsFormatOutput {
    pub citations: Vec<String>,
    pub bibliography: String,
}

enum WorkerRequest {
    FormatItems {
        style_xml: String,
        locale_xml: String,
        items_json: String,
        mode: String,
        output_format: String,
        reply: Sender<Result<JsFormatOutput>>,
    },
    FormatDocument {
        style_xml: String,
        locale_xml: String,
        items_json: String,
        clusters_json: String,
        output_format: String,
        reply: Sender<Result<JsFormatOutput>>,
    },
    Shutdown,
}

/// Handle to a persistent warm QuickJS-NG thread hosting `citeproc-js` + an LRU cache of
/// compiled `CSL.Engine` instances (cap 8).
pub(crate) struct CiteprocWorker {
    tx: Mutex<Sender<WorkerRequest>>,
}

impl CiteprocWorker {
    /// Spawn the persistent QuickJS-NG worker thread, loading `citeproc_commonjs.js` once.
    pub fn spawn(citeproc_js_path: &Path) -> Result<Self> {
        let citeproc_source = fs::read_to_string(citeproc_js_path).with_context(|| {
            format!(
                "failed to read citeproc-js bundle at {}",
                citeproc_js_path.display()
            )
        })?;

        let (tx, rx) = mpsc::channel::<WorkerRequest>();
        let (init_tx, init_rx) = mpsc::channel::<Result<()>>();

        thread::Builder::new()
            .name("zn-citeproc-qjs".to_owned())
            .stack_size(WORKER_THREAD_STACK_BYTES)
            .spawn(move || {
                let runtime_init = init_quickjs_context(&citeproc_source);
                match runtime_init {
                    Ok((_rt, ctx)) => {
                        let _ = init_tx.send(Ok(()));
                        while let Ok(req) = rx.recv() {
                            match req {
                                WorkerRequest::FormatItems {
                                    style_xml,
                                    locale_xml,
                                    items_json,
                                    mode,
                                    output_format,
                                    reply,
                                } => {
                                    let res = call_zn_format_items(
                                        &ctx,
                                        style_xml,
                                        locale_xml,
                                        items_json,
                                        mode,
                                        output_format,
                                    );
                                    let _ = reply.send(res);
                                }
                                WorkerRequest::FormatDocument {
                                    style_xml,
                                    locale_xml,
                                    items_json,
                                    clusters_json,
                                    output_format,
                                    reply,
                                } => {
                                    let res = call_zn_format_document(
                                        &ctx,
                                        style_xml,
                                        locale_xml,
                                        items_json,
                                        clusters_json,
                                        output_format,
                                    );
                                    let _ = reply.send(res);
                                }
                                WorkerRequest::Shutdown => break,
                            }
                        }
                    }
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                    }
                }
            })
            .context("failed to spawn zn-citeproc-qjs worker thread")?;

        init_rx
            .recv()
            .map_err(|_| anyhow!("zn-citeproc-qjs worker thread exited during startup"))??;

        Ok(Self { tx: Mutex::new(tx) })
    }

    pub fn format_items(
        &self,
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        mode: &str,
        output_format: &str,
    ) -> Result<JsFormatOutput> {
        let (reply_tx, reply_rx) = mpsc::channel();
        {
            let guard = self
                .tx
                .lock()
                .map_err(|_| anyhow!("citeproc worker channel mutex poisoned"))?;
            guard
                .send(WorkerRequest::FormatItems {
                    style_xml: style_xml.to_owned(),
                    locale_xml: locale_xml.to_owned(),
                    items_json: items_json.to_owned(),
                    mode: mode.to_owned(),
                    output_format: output_format.to_owned(),
                    reply: reply_tx,
                })
                .map_err(|_| anyhow!("citeproc worker thread is no longer running"))?;
        }
        reply_rx
            .recv()
            .map_err(|_| anyhow!("citeproc worker thread dropped response channel"))?
    }

    pub fn format_document(
        &self,
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        clusters_json: &str,
        output_format: &str,
    ) -> Result<JsFormatOutput> {
        let (reply_tx, reply_rx) = mpsc::channel();
        {
            let guard = self
                .tx
                .lock()
                .map_err(|_| anyhow!("citeproc worker channel mutex poisoned"))?;
            guard
                .send(WorkerRequest::FormatDocument {
                    style_xml: style_xml.to_owned(),
                    locale_xml: locale_xml.to_owned(),
                    items_json: items_json.to_owned(),
                    clusters_json: clusters_json.to_owned(),
                    output_format: output_format.to_owned(),
                    reply: reply_tx,
                })
                .map_err(|_| anyhow!("citeproc worker thread is no longer running"))?;
        }
        reply_rx
            .recv()
            .map_err(|_| anyhow!("citeproc worker thread dropped response channel"))?
    }
}

impl Drop for CiteprocWorker {
    fn drop(&mut self) {
        if let Ok(guard) = self.tx.lock() {
            let _ = guard.send(WorkerRequest::Shutdown);
        }
    }
}

/// Compile a JavaScript bundle (such as `citeproc_commonjs.js`) into QuickJS-NG serialized
/// module bytecode via `rquickjs::Module::declare` + `Module::write_le`.
pub fn compile_bytecode_cache(js_source: &str) -> Result<Vec<u8>> {
    let rt = Runtime::new().map_err(|e| anyhow!("QuickJS Runtime::new failed: {e}"))?;
    rt.set_max_stack_size(QJS_MAX_STACK_BYTES);
    rt.set_memory_limit(QJS_MEMORY_LIMIT_BYTES);
    let ctx = Context::full(&rt).map_err(|e| anyhow!("QuickJS Context::full failed: {e}"))?;

    let wrapped = format!(
        "const module = {{ exports: {{}} }};\n\
         const exports = module.exports;\n\
         var DOMParser;\n\
         {js_source}\n\
         export const CSL = module.exports;\n\
         export default module.exports;\n"
    );

    ctx.with(|ctx| {
        let module = Module::declare(ctx.clone(), "citeproc_commonjs.js", wrapped)
            .catch(&ctx)
            .map_err(|e| anyhow!("QuickJS Module::declare failed: {e}"))?;
        let bytes = module
            .write_le()
            .catch(&ctx)
            .map_err(|e| anyhow!("QuickJS Module::write_le failed: {e}"))?;
        Ok(bytes)
    })
}

fn init_quickjs_context(citeproc_source: &str) -> Result<(Runtime, Context)> {
    let rt = Runtime::new().map_err(|e| anyhow!("QuickJS Runtime::new failed: {e}"))?;
    rt.set_max_stack_size(QJS_MAX_STACK_BYTES);
    rt.set_memory_limit(QJS_MEMORY_LIMIT_BYTES);
    let ctx = Context::full(&rt).map_err(|e| anyhow!("QuickJS Context::full failed: {e}"))?;

    ctx.with(|ctx| {
        let mut opts = EvalOptions::default();
        opts.global = true;
        opts.strict = false;

        // 1. Minimal console / dump shims so citeproc-js warnings never throw ReferenceError.
        ctx.eval_with_options::<(), _>(
            r#"
            if (typeof globalThis.console === "undefined") {
                globalThis.console = { log() {}, warn() {}, error() {}, debug() {} };
            }
            if (typeof globalThis.dump === "undefined") {
                globalThis.dump = function() {};
            }
            "#,
            opts,
        )
        .catch(&ctx)
        .map_err(|e| anyhow!("QuickJS shim init failed: {e}"))?;

        // 2. Load citeproc_commonjs.js inside a CommonJS shim and expose globalThis.CSL.
        let mut cjs_opts = EvalOptions::default();
        cjs_opts.global = true;
        cjs_opts.strict = false;

        let loader_script = format!(
            "(function() {{\n\
                const module = {{ exports: {{}} }};\n\
                const exports = module.exports;\n\
                var DOMParser;\n\
                {citeproc_source}\n\
                globalThis.CSL = module.exports;\n\
            }})();"
        );
        ctx.eval_with_options::<(), _>(loader_script, cjs_opts)
            .catch(&ctx)
            .map_err(|e| anyhow!("loading citeproc_commonjs.js failed: {e}"))?;

        // 3. Install LRU engine cache (cap 8) + formatting helpers.
        let mut helper_opts = EvalOptions::default();
        helper_opts.global = true;
        helper_opts.strict = true;

        ctx.eval_with_options::<(), _>(ZN_CITEPROC_HELPERS_JS, helper_opts)
            .catch(&ctx)
            .map_err(|e| anyhow!("installing __znFormatItems helpers failed: {e}"))?;

        Ok::<(), anyhow::Error>(())
    })?;

    Ok((rt, ctx))
}

fn call_zn_format_items(
    ctx: &Context,
    style_xml: String,
    locale_xml: String,
    items_json: String,
    mode: String,
    output_format: String,
) -> Result<JsFormatOutput> {
    ctx.with(|ctx| {
        let func: Function = ctx
            .globals()
            .get("__znFormatItems")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing global __znFormatItems: {e}"))?;
        let raw_json: String = func
            .call((style_xml, locale_xml, items_json, mode, output_format))
            .catch(&ctx)
            .map_err(|e| anyhow!("__znFormatItems threw JS error: {e}"))?;
        serde_json::from_str(&raw_json)
            .with_context(|| format!("failed to parse __znFormatItems JSON output: {raw_json}"))
    })
}

fn call_zn_format_document(
    ctx: &Context,
    style_xml: String,
    locale_xml: String,
    items_json: String,
    clusters_json: String,
    output_format: String,
) -> Result<JsFormatOutput> {
    ctx.with(|ctx| {
        let func: Function = ctx
            .globals()
            .get("__znFormatDocument")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing global __znFormatDocument: {e}"))?;
        let raw_json: String = func
            .call((style_xml, locale_xml, items_json, clusters_json, output_format))
            .catch(&ctx)
            .map_err(|e| anyhow!("__znFormatDocument threw JS error: {e}"))?;
        serde_json::from_str(&raw_json)
            .with_context(|| format!("failed to parse __znFormatDocument JSON output: {raw_json}"))
    })
}

const ZN_CITEPROC_HELPERS_JS: &str = r#"
(function() {
    if (!globalThis.CSL || typeof globalThis.CSL.Engine !== "function") {
        throw new Error("CSL.Engine was not initialized by citeproc_commonjs.js");
    }

    const ENGINE_CACHE_CAP = 8;
    const engineCache = new Map();

    function fnv1a(str) {
        let h = 2166136261;
        for (let i = 0; i < str.length; i++) {
            h ^= str.charCodeAt(i);
            h = Math.imul(h, 16777619);
        }
        return (h >>> 0).toString(16);
    }

    function extractLocaleFromXml(xml, fallback) {
        const m = xml.match(/xml:lang="([^"]+)"/) || xml.match(/default-locale="([^"]+)"/);
        return (m && m[1]) ? m[1] : fallback;
    }

    function extractStyleIdFromXml(xml) {
        const m = xml.match(/<info>[\s\S]*?<id>([\s\S]*?)<\/id>/);
        return (m && m[1]) ? m[1].trim() : "inline-style";
    }

    function acquireEngine(styleXml, localeXml) {
        const styleId = extractStyleIdFromXml(styleXml);
        const locale = extractLocaleFromXml(localeXml, extractLocaleFromXml(styleXml, "en-US"));
        const cacheKey = styleId + "\0" + locale + "\0" + styleXml.length + "\0" + fnv1a(styleXml) + "\0" + localeXml.length;

        const hit = engineCache.get(cacheKey);
        if (hit && hit.styleXml === styleXml && hit.localeXml === localeXml) {
            engineCache.delete(cacheKey);
            engineCache.set(cacheKey, hit);
            hit.items = Object.create(null);
            hit.engine.restoreProcessorState([]);
            return hit;
        }

        const holder = {
            key: cacheKey,
            styleXml,
            localeXml,
            items: Object.create(null),
            engine: null,
        };
        const sys = {
            retrieveLocale: function(_lang) {
                return holder.localeXml;
            },
            retrieveItem: function(id) {
                return holder.items[id];
            },
        };

        holder.engine = new globalThis.CSL.Engine(sys, styleXml, locale, false);

        if (engineCache.size >= ENGINE_CACHE_CAP) {
            const oldestKey = engineCache.keys().next().value;
            if (oldestKey !== undefined) {
                engineCache.delete(oldestKey);
            }
        }
        engineCache.set(cacheKey, holder);
        return holder;
    }

    function evictHolder(holder) {
        if (engineCache.get(holder.key) === holder) {
            engineCache.delete(holder.key);
        }
    }

    function buildBibString(engine) {
        const bib = engine.makeBibliography();
        if (!bib) return "";
        const params = bib[0] || {};
        const entries = bib[1] || [];
        const start = params.bibstart || "";
        const end = params.bibend || "";
        return (start + entries.join("") + end).trim();
    }

    function prepareItemMap(itemsJson) {
        const parsed = JSON.parse(itemsJson);
        const list = Array.isArray(parsed) ? parsed : [];
        const map = Object.create(null);
        const ids = [];
        for (let i = 0; i < list.length; i++) {
            const item = list[i];
            if (!item || typeof item !== "object") continue;
            const id = (item.id !== undefined && item.id !== null && String(item.id).length > 0)
                ? String(item.id)
                : ("item_" + i);
            item.id = id;
            map[id] = item;
            ids.push(id);
        }
        return { map, ids };
    }

    globalThis.__znFormatItems = function(styleXml, localeXml, itemsJson, mode, outputFormat) {
        const fmt = outputFormat === "html" ? "html" : "text";
        const effectiveMode = mode || "both";
        const { map, ids } = prepareItemMap(itemsJson);

        if (ids.length === 0) {
            return JSON.stringify({ citations: [], bibliography: "" });
        }

        const holder = acquireEngine(styleXml, localeXml);
        holder.items = map;
        try {
            const engine = holder.engine;
            engine.setOutputFormat(fmt);
            engine.restoreProcessorState([]);
            engine.updateItems(ids);

            const isNote = engine.opt && engine.opt.xclass === "note";
            let citations = [];
            let bibliography = "";

            if (effectiveMode === "bibliography") {
                bibliography = buildBibString(engine);
            } else if (effectiveMode === "preview") {
                const latest = Object.create(null);
                const pre = [];
                for (let i = 0; i < ids.length; i++) {
                    const cid = "pv" + i;
                    const ni = isNote ? (i + 1) : 0;
                    const res = engine.processCitationCluster(
                        { citationID: cid, citationItems: [{ id: ids[i] }], properties: { noteIndex: ni } },
                        pre.slice(),
                        []
                    );
                    const changed = (res && res[1]) ? res[1] : [];
                    for (let k = 0; k < changed.length; k++) {
                        latest[changed[k][2]] = changed[k][1];
                    }
                    pre.push([cid, ni]);
                }
                citations = ids.map((_, i) => String(latest["pv" + i] || "").trim());
                bibliography = buildBibString(engine);
            } else {
                const res = engine.processCitationCluster(
                    {
                        citationID: "c0",
                        citationItems: ids.map(id => ({ id })),
                        properties: { noteIndex: isNote ? 1 : 0 },
                    },
                    [],
                    []
                );
                const changed = (res && res[1]) ? res[1] : [];
                const text = changed.map(entry => entry[1]).join("").trim();
                citations = [text];
                if (effectiveMode !== "citation") {
                    bibliography = buildBibString(engine);
                }
            }

            return JSON.stringify({ citations, bibliography });
        } catch (err) {
            evictHolder(holder);
            const msg = (err && err.message) ? (err.message + "\n" + (err.stack || "")) : String(err);
            throw new Error("citeproc-js error: " + msg);
        } finally {
            holder.items = Object.create(null);
        }
    };

    globalThis.__znFormatDocument = function(styleXml, localeXml, itemsJson, clustersJson, outputFormat) {
        const fmt = outputFormat === "html" ? "html" : "text";
        const { map } = prepareItemMap(itemsJson);
        const clusters = JSON.parse(clustersJson);

        if (!Array.isArray(clusters) || clusters.length === 0) {
            return JSON.stringify({ citations: [], bibliography: "" });
        }

        const holder = acquireEngine(styleXml, localeXml);
        holder.items = map;
        try {
            const engine = holder.engine;
            engine.setOutputFormat(fmt);
            engine.restoreProcessorState([]);

            const isNote = engine.opt && engine.opt.xclass === "note";
            const latest = Object.create(null);
            const pre = [];
            let noteCounter = 1;

            for (let i = 0; i < clusters.length; i++) {
                const rawCluster = Array.isArray(clusters[i]) ? clusters[i] : [];
                const validIds = [];
                for (let j = 0; j < rawCluster.length; j++) {
                    const id = String(rawCluster[j]);
                    if (map[id]) validIds.push(id);
                }
                if (validIds.length === 0) {
                    continue;
                }
                const cid = "c" + i;
                const ni = isNote ? (noteCounter++) : 0;
                const res = engine.processCitationCluster(
                    {
                        citationID: cid,
                        citationItems: validIds.map(id => ({ id })),
                        properties: { noteIndex: ni },
                    },
                    pre.slice(),
                    []
                );
                const changed = (res && res[1]) ? res[1] : [];
                for (let k = 0; k < changed.length; k++) {
                    latest[changed[k][2]] = changed[k][1];
                }
                pre.push([cid, ni]);
            }

            const citations = clusters.map((_, i) => String(latest["c" + i] || "").trim());
            const bibliography = pre.length > 0 ? buildBibString(engine) : "";
            return JSON.stringify({ citations, bibliography });
        } catch (err) {
            evictHolder(holder);
            const msg = (err && err.message) ? (err.message + "\n" + (err.stack || "")) : String(err);
            throw new Error("citeproc-js error: " + msg);
        } finally {
            holder.items = Object.create(null);
        }
    };
})();
"#;
