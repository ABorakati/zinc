// Shared citeproc-js glue: installed as globalThis.__znFormatItems / __znFormatDocument.
// Used verbatim by the desktop JS workers (Brimstone / V8) and the browser edition, so both
// editions format identically. Requires globalThis.CSL (see citeproc_wrap_head.js).
(function() {
    "use strict";
    if (!globalThis.CSL || typeof globalThis.CSL.Engine !== "function") {
        throw new Error("CSL.Engine was not initialized by citeproc_commonjs.js");
    }

    // citeproc-js looks up every <macro name="..."> it expands with getNodesByName, which walks the
    // whole style tree each time (~7,900 walks to build APA). Index the macros of a parsed style
    // once, on its first lookup. Lookups the index does not cover (other node names, a node other
    // than the style root, a name the style lacks) use the original walk.
    const xmlJson = globalThis.CSL.XmlJSON && globalThis.CSL.XmlJSON.prototype;
    if (xmlJson && !xmlJson.getNodesByName.__znUnindexed) {
        const unindexed = xmlJson.getNodesByName;
        const macroIndex = new WeakMap(); // style root -> Map(macro name -> [nodes])
        const indexed = function(myjson, name, nameattrval, ret) {
            if (name !== "macro" || !nameattrval || ret || !myjson || myjson !== this.dataObj) {
                return unindexed.call(this, myjson, name, nameattrval, ret);
            }
            let byName = macroIndex.get(myjson);
            if (!byName) {
                byName = new Map();
                const all = unindexed.call(this, myjson, "macro");
                for (let i = 0; i < all.length; i++) {
                    const key = all[i].attrs && all[i].attrs.name;
                    if (!byName.has(key)) {
                        byName.set(key, []);
                    }
                    byName.get(key).push(all[i]);
                }
                macroIndex.set(myjson, byName);
            }
            const hit = byName.get(nameattrval);
            return hit ? hit.slice() : unindexed.call(this, myjson, name, nameattrval);
        };
        indexed.__znUnindexed = unindexed;
        xmlJson.getNodesByName = indexed;
    }

    const ENGINE_CACHE_CAP = 8;
    const engineCache = new Map();
    let engineBuilds = 0;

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
        // As Zotero (Zotero.Style.getCiteProc): names are not re-parsed, so a surname such as
        // "van der Berg" stays whole ("van der Berg, Pieter", sorted under V), not split into a
        // particle ("Berg, Pieter van der").
        holder.engine.opt.development_extensions.parse_names = false;
        engineBuilds++;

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

    // Drop every cached CSL.Engine (used by the host under memory pressure).
    globalThis.__znClearEngines = function() {
        engineCache.clear();
    };

    // Drop every cached CSL.Engine and nothing else (document sessions stay): used after a
    // request was stopped mid-run, which can leave the engine it used half-updated.
    globalThis.__znClearEngineCache = function() {
        engineCache.clear();
    };

    // Number of CSL.Engine instances built so far (cache misses); used by tests.
    globalThis.__znEngineBuilds = function() {
        return engineBuilds;
    };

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
