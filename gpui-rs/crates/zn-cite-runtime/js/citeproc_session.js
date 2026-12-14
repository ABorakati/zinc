// Persistent per-document citeproc-js sessions, the way Zotero's word-processor integration
// keeps one CSL.Engine per document and sends it only what changed:
// processCitationCluster(citation, citationsPre, citationsPost) returns just the clusters whose
// output changed (renumbering, ibid./subsequent, disambiguation included).
//
// Installed as globalThis.__znSession(op, argsJson) -> resultJson. Used verbatim by the desktop
// desktop JS workers (Brimstone / V8) and the browser edition, after citeproc_helpers.js. Requires
// globalThis.CSL. Every error message starts with a code the host matches on:
//   ZN_SESSION_MISSING  no session under that key (evicted, closed, or never opened)
//   ZN_SESSION_STALE    the request names citations the session does not know (out of sync)
//   ZN_SESSION_BAD      malformed request
// Anything else is a citeproc-js failure; the session is dropped so the next call rebuilds.
(function() {
    "use strict";
    if (!globalThis.CSL || typeof globalThis.CSL.Engine !== "function") {
        throw new Error("CSL.Engine was not initialized by citeproc_commonjs.js");
    }

    let sessionCap = 4;
    // key -> session; Map order is least- to most-recently used.
    const sessions = new Map();

    function codeError(code, msg) {
        return new Error(code + ": " + msg);
    }

    function extractLocaleFromXml(xml, fallback) {
        const m = xml.match(/xml:lang="([^"]+)"/) || xml.match(/default-locale="([^"]+)"/);
        return (m && m[1]) ? m[1] : fallback;
    }

    function normItem(item, i) {
        if (!item || typeof item !== "object") return null;
        const id = (item.id !== undefined && item.id !== null && String(item.id).length > 0)
            ? String(item.id)
            : ("item_" + i);
        item.id = id;
        return item;
    }

    // A cluster as the host sends it: {id, items: [{id, locator?, label?, prefix?, suffix?,
    // "suppress-author"?, "author-only"?}], noteIndex?, unsorted?}. A bare array of item ids is
    // accepted too.
    function normCluster(raw, fallbackId) {
        if (Array.isArray(raw)) raw = { items: raw };
        if (!raw || typeof raw !== "object") throw codeError("ZN_SESSION_BAD", "cluster must be an object");
        const id = (raw.id !== undefined && raw.id !== null && String(raw.id).length > 0)
            ? String(raw.id)
            : fallbackId;
        if (!id) throw codeError("ZN_SESSION_BAD", "cluster has no id");
        const items = (Array.isArray(raw.items) ? raw.items : []).map(ci => {
            if (typeof ci === "string" || typeof ci === "number") return { id: String(ci) };
            const out = {};
            for (const k of Object.keys(ci || {})) {
                const v = ci[k];
                if (v === null || v === undefined || v === "" || v === false) continue;
                out[k] = v;
            }
            out.id = String(ci && ci.id !== undefined ? ci.id : "");
            return out;
        });
        const ni = Number(raw.noteIndex);
        return {
            id,
            items,
            noteIndex: Number.isFinite(ni) && ni > 0 ? Math.floor(ni) : null,
            unsorted: !!raw.unsorted,
        };
    }

    function newEngine(s) {
        const sys = {
            retrieveLocale: function(_lang) {
                return s.localeXml;
            },
            retrieveItem: function(id) {
                return s.items[id];
            },
        };
        const lang = extractLocaleFromXml(s.localeXml, extractLocaleFromXml(s.styleXml, "en-US"));
        const engine = new globalThis.CSL.Engine(sys, s.styleXml, lang, false);
        // As Zotero: names are not re-parsed ("van der Berg" stays one surname).
        engine.opt.development_extensions.parse_names = false;
        engine.setOutputFormat(s.fmt);
        return engine;
    }

    function getSession(key) {
        const s = sessions.get(key);
        if (!s) throw codeError("ZN_SESSION_MISSING", "no citation session for this document");
        sessions.delete(key);
        sessions.set(key, s);
        return s;
    }

    function evictOver(cap) {
        while (sessions.size > cap) {
            const oldest = sessions.keys().next().value;
            if (oldest === undefined) break;
            sessions.delete(oldest);
        }
    }

    function validItems(s, c) {
        return c.items.filter(ci => ci.id && s.items[ci.id]);
    }

    function hasValid(s, c) {
        for (const ci of c.items) if (ci.id && s.items[ci.id]) return true;
        return false;
    }

    // A note-style cluster with no explicit noteIndex gets the next note number among the
    // non-empty clusters, as __znFormatDocument numbers them; in-text clusters always use 0.
    function assignAutoNotes(s) {
        let counter = 1;
        for (const cid of s.order) {
            const c = s.clusters.get(cid);
            if (!hasValid(s, c)) {
                c.ni = 0;
                continue;
            }
            const auto = counter++;
            c.ni = s.isNote ? (c.noteIndex !== null ? c.noteIndex : auto) : 0;
        }
    }

    function cpCitation(s, c) {
        const props = { noteIndex: c.ni };
        if (c.unsorted) props.unsorted = true;
        return {
            citationID: c.id,
            citationItems: validItems(s, c).map(ci => Object.assign({}, ci)),
            properties: props,
        };
    }

    function cpList(s, ids) {
        const out = [];
        for (const cid of ids) {
            const c = s.clusters.get(cid);
            if (c && hasValid(s, c)) out.push([cid, c.ni]);
        }
        return out;
    }

    function processAt(s, pos) {
        const cid = s.order[pos];
        const c = s.clusters.get(cid);
        const res = s.engine.processCitationCluster(
            cpCitation(s, c),
            cpList(s, s.order.slice(0, pos)),
            cpList(s, s.order.slice(pos + 1))
        );
        const changed = (res && res[1]) ? res[1] : [];
        for (let k = 0; k < changed.length; k++) {
            s.texts.set(changed[k][2], String(changed[k][1] || "").trim());
        }
    }

    // Every cluster through a reset engine in document order: exactly __znFormatDocument's pass.
    function fullPass(s) {
        s.engine.updateUncitedItems([]); // restoreProcessorState keeps uncited items and their numbers
        s.engine.restoreProcessorState([]);
        s.texts = new Map();
        assignAutoNotes(s);
        const pre = [];
        for (const cid of s.order) {
            const c = s.clusters.get(cid);
            if (!hasValid(s, c)) continue;
            const res = s.engine.processCitationCluster(cpCitation(s, c), pre.slice(), []);
            const changed = (res && res[1]) ? res[1] : [];
            for (let k = 0; k < changed.length; k++) {
                s.texts.set(changed[k][2], String(changed[k][1] || "").trim());
            }
            pre.push([cid, c.ni]);
        }
        if (s.uncited.length) s.engine.updateUncitedItems(s.uncited.filter(id => s.items[id]));
        s.cited = pre.length;
    }

    function textOf(s, cid) {
        const c = s.clusters.get(cid);
        if (!c || !hasValid(s, c)) return "";
        return s.texts.get(cid) || "";
    }

    function snapshot(s) {
        const m = new Map();
        for (const cid of s.order) m.set(cid, textOf(s, cid));
        return m;
    }

    function diff(s, before, removed) {
        const changes = [];
        for (let i = 0; i < s.order.length; i++) {
            const cid = s.order[i];
            const t = textOf(s, cid);
            if (!before.has(cid) || before.get(cid) !== t) changes.push({ index: i, id: cid, text: t });
        }
        return { changes, removed: removed || [] };
    }

    // The spaces a bibliography entry ends with in citeproc-js's plain-text output (before the
    // line break that ends the entry).
    function trailingSpaces(entryText) {
        let end = entryText.length;
        if (entryText.endsWith("\n")) end -= entryText.endsWith("\r\n") ? 2 : 1;
        let start = end;
        while (start > 0 && entryText[start - 1] === " ") start--;
        return entryText.slice(start, end);
    }

    // The spaces each entry ends with, from the engine's own plain-text output: HTML cannot tell
    // them from layout whitespace. The engine is back on the session's format after.
    function entryTrailing(s, entries) {
        if (s.fmt === "text") return entries.map(trailingSpaces);
        s.engine.setOutputFormat("text");
        try {
            const text = s.engine.makeBibliography();
            return text ? text[1].map(trailingSpaces) : [];
        } finally {
            s.engine.setOutputFormat(s.fmt);
        }
    }

    // The bibliography as one string, and entry by entry with the item ids of each entry and the
    // style's layout settings (what a word processor needs for its bibliography editor and the
    // Bibliography paragraph style). detail is null when the style has no bibliography.
    function bibOut(s) {
        if (s.cited === 0 && !s.uncited.length) return { text: "", detail: { entries: [], params: {} } };
        const bib = s.engine.makeBibliography();
        if (!bib) return { text: "", detail: null };
        const params = bib[0] || {};
        const entries = bib[1] || [];
        const trailing = entryTrailing(s, entries);
        const ids = Array.isArray(params.entry_ids) ? params.entry_ids : [];
        return {
            text: ((params.bibstart || "") + entries.join("") + (params.bibend || "")).trim(),
            detail: {
                entries: entries.map((html, i) => ({
                    ids: (Array.isArray(ids[i]) ? ids[i] : []).map(String),
                    html: String(html),
                    trailing: trailing[i] || "",
                })),
                params: {
                    hangingindent: !!params.hangingindent,
                    "second-field-align": params["second-field-align"] || false,
                    linespacing: params.linespacing,
                    entryspacing: params.entryspacing,
                    maxoffset: params.maxoffset,
                },
            },
        };
    }

    function finish(s, out, a) {
        s.cited = countValid(s);
        out.citationCount = s.order.length;
        if (a.wantBibliography) {
            const b = bibOut(s);
            out.bibliography = b.text;
            out.bibliographyDetail = b.detail;
        }
        return out;
    }

    function mergeItems(s, list) {
        const changed = [];
        if (!Array.isArray(list)) return changed;
        for (let i = 0; i < list.length; i++) {
            const item = normItem(list[i], i);
            if (!item) continue;
            const prev = s.items[item.id];
            if (prev && JSON.stringify(prev) !== JSON.stringify(item)) changed.push(item.id);
            s.items[item.id] = item;
        }
        return changed;
    }

    // Item ids in order of first citation (what numbered styles number by).
    function itemOrder(s) {
        const seen = new Set();
        const out = [];
        for (const cid of s.order) {
            const c = s.clusters.get(cid);
            for (const ci of validItems(s, c)) {
                if (!seen.has(ci.id)) {
                    seen.add(ci.id);
                    out.push(ci.id);
                }
            }
        }
        return out;
    }

    // citeproc-js updates a kept engine correctly when citations and items are added, edited or
    // moved, but not when an item leaves the document (its disambiguation of other items stays)
    // or, in a numbered style, when the order of first citation of the remaining items changes
    // (numbers are not reassigned). In note styles a change of that order moves first/subsequent
    // forms, and short-form disambiguation is not undone either. Those cases take a full pass on
    // the kept engine instead, as does a note-style edit that brings in a new item.
    function needsFullPass(s, oldItemOrder, oldNotes) {
        // A note style whose existing notes were renumbered (a footnote inserted or deleted
        // before them): citeproc-js re-renders their "(n 5)" back-references but drops the
        // short-form disambiguation it had added.
        if (s.isNote && oldNotes) {
            for (const [cid, ni] of oldNotes) {
                const c = s.clusters.get(cid);
                if (c && hasValid(s, c) && c.ni !== ni) return true;
            }
        }
        const now = itemOrder(s);
        const nowSet = new Set(now);
        for (const id of oldItemOrder) if (!nowSet.has(id)) return true;
        if (!s.numbered && !s.isNote) return false;
        const oldSet = new Set(oldItemOrder);
        // Numbered styles number uncited items after the cited ones, and a kept engine renumbers
        // wrongly around them.
        if (s.numbered && s.uncited.length) return true;
        // A new item in a note style can make other items' short forms ambiguous, and citeproc-js
        // does not always re-render the earlier clusters for that.
        if (s.isNote) for (const id of now) if (!oldSet.has(id)) return true;
        const kept = now.filter(id => oldSet.has(id));
        for (let i = 0; i < kept.length; i++) if (kept[i] !== oldItemOrder[i]) return true;
        return false;
    }

    function noteSnapshot(s) {
        const m = new Map();
        for (const cid of s.order) {
            const c = s.clusters.get(cid);
            if (hasValid(s, c)) m.set(cid, c.ni);
        }
        return m;
    }

    function countValid(s) {
        let n = 0;
        for (const cid of s.order) if (hasValid(s, s.clusters.get(cid))) n++;
        return n;
    }

    // Context list [[citationID, noteIndex], ...] -> ids, checking every one is known.
    function contextIds(s, list, what) {
        if (!Array.isArray(list)) throw codeError("ZN_SESSION_BAD", what + " must be an array");
        return list.map(entry => {
            const cid = String(Array.isArray(entry) ? entry[0] : entry);
            const c = s.clusters.get(cid);
            if (!c) throw codeError("ZN_SESSION_STALE", what + " names citation " + cid + " the session does not know");
            const ni = Array.isArray(entry) ? Number(entry[1]) : NaN;
            if (Number.isFinite(ni) && ni > 0) c.noteIndex = Math.floor(ni);
            return cid;
        });
    }

    // A session for open/once, formatted with a full pass. `old`: the session previously under
    // the key, whose engine is reused when style, locale and format match.
    function buildSession(a, old) {
        if (typeof a.styleXml !== "string" || typeof a.localeXml !== "string") {
            throw codeError("ZN_SESSION_BAD", "styleXml and localeXml are required");
        }
        const fmt = a.format === "html" ? "html" : "text";
        const reuse = old && old.styleXml === a.styleXml && old.localeXml === a.localeXml
            && old.fmt === fmt;
        const s = reuse ? old : {
            styleXml: a.styleXml,
            localeXml: a.localeXml,
            fmt,
            engine: null,
        };
        s.items = Object.create(null);
        mergeItems(s, a.items);
        s.clusters = new Map();
        s.order = [];
        const raw = Array.isArray(a.clusters) ? a.clusters : [];
        for (let i = 0; i < raw.length; i++) {
            const c = normCluster(raw[i], "c" + i);
            if (s.clusters.has(c.id)) throw codeError("ZN_SESSION_BAD", "duplicate citation id " + c.id);
            s.clusters.set(c.id, c);
            s.order.push(c.id);
        }
        s.uncited = Array.isArray(a.uncited) ? a.uncited.map(String) : [];
        if (!s.engine) s.engine = newEngine(s);
        s.isNote = !!(s.engine.opt && s.engine.opt.xclass === "note");
        s.numbered = /citation-number/.test(s.styleXml);
        fullPass(s);
        return s;
    }

    const ops = {
        // {key, styleXml, localeXml, format, items, clusters, uncited?, cap?, wantBibliography?}
        open(a) {
            if (Number.isFinite(a.cap) && a.cap >= 1) sessionCap = Math.floor(a.cap);
            const old = sessions.get(a.key);
            sessions.delete(a.key);
            const s = buildSession(a, old);
            sessions.set(a.key, s);
            evictOver(sessionCap);
            const out = diff(s, new Map(), []);
            out.citations = s.order.map(cid => textOf(s, cid));
            out.reused = s.engine === (old && old.engine);
            return finish(s, out, a);
        },

        // Same arguments as open: format the whole document without keeping a session (one-off
        // requests), so no open session is evicted for it.
        once(a) {
            const s = buildSession(a, null);
            const out = diff(s, new Map(), []);
            out.citations = s.order.map(cid => textOf(s, cid));
            return finish(s, out, a);
        },

        // {key, cluster, pre: [[id, noteIndex]...], post: [...], items?, wantBibliography?}
        // Inserts, edits or moves one cluster; clusters missing from pre + post are deleted.
        update(a) {
            const s = getSession(a.key);
            const c = normCluster(a.cluster, null);
            const preIds = contextIds(s, a.pre || [], "pre");
            const postIds = contextIds(s, a.post || [], "post");
            const order = preIds.concat([c.id], postIds);
            if (new Set(order).size !== order.length) throw codeError("ZN_SESSION_BAD", "a citation appears twice");
            const before = snapshot(s);
            const oldItems = itemOrder(s);
            const oldNotes = noteSnapshot(s);
            const itemChanges = mergeItems(s, a.items);
            const keep = new Set(order);
            const removed = s.order.filter(cid => !keep.has(cid));
            const oldPos = s.order.indexOf(c.id);
            for (const cid of removed) s.clusters.delete(cid);
            s.clusters.set(c.id, c);
            const prevOrder = s.order;
            s.order = order;
            assignAutoNotes(s);
            if (itemChanges.length || needsFullPass(s, oldItems, oldNotes)) {
                // Item data changed under clusters already formatted, or an edit citeproc-js
                // cannot apply incrementally: reformat everything on the kept engine.
                fullPass(s);
                return finish(s, Object.assign(diff(s, before, removed), { rebuilt: true }), a);
            }
            const pos = preIds.length;
            if (hasValid(s, c)) {
                processAt(s, pos);
            } else {
                // Nothing citeable left in it: let citeproc drop it by reprocessing a neighbour.
                s.texts.delete(c.id);
                const at = oldPos >= 0 ? oldPos : pos;
                reprocessNear(s, at, prevOrder);
            }
            return finish(s, diff(s, before, removed), a);
        },

        // {key, ids: [...], order: [[id, noteIndex]...] (the remaining clusters), wantBibliography?}
        remove(a) {
            const s = getSession(a.key);
            const ids = new Set((Array.isArray(a.ids) ? a.ids : []).map(String));
            const order = a.order === undefined || a.order === null
                ? s.order.filter(cid => !ids.has(cid))
                : contextIds(s, a.order, "order");
            if (new Set(order).size !== order.length) throw codeError("ZN_SESSION_BAD", "a citation appears twice");
            const before = snapshot(s);
            const oldItems = itemOrder(s);
            const oldNotes = noteSnapshot(s);
            const keep = new Set(order);
            const removed = s.order.filter(cid => !keep.has(cid));
            const firstRemoved = s.order.findIndex(cid => !keep.has(cid));
            const prevOrder = s.order;
            for (const cid of removed) {
                s.clusters.delete(cid);
                s.texts.delete(cid);
            }
            s.order = order;
            assignAutoNotes(s);
            if (needsFullPass(s, oldItems, oldNotes)) {
                fullPass(s);
                return finish(s, Object.assign(diff(s, before, removed), { rebuilt: true }), a);
            }
            reprocessNear(s, firstRemoved < 0 ? 0 : firstRemoved, prevOrder);
            return finish(s, diff(s, before, removed), a);
        },

        // {key, items: [...], wantBibliography?}: new data for some items (edited in the library).
        updateItems(a) {
            const s = getSession(a.key);
            const before = snapshot(s);
            const changed = mergeItems(s, a.items);
            if (changed.length) {
                assignAutoNotes(s);
                fullPass(s);
            }
            return finish(s, Object.assign(diff(s, before, []), { rebuilt: changed.length > 0 }), a);
        },

        // {key, uncited: [...], wantBibliography?}
        setUncited(a) {
            const s = getSession(a.key);
            s.uncited = Array.isArray(a.uncited) ? a.uncited.map(String) : [];
            s.engine.updateUncitedItems(s.uncited.filter(id => s.items[id]));
            return finish(s, { changes: [], removed: [] }, a);
        },

        // {key}
        bibliography(a) {
            const s = getSession(a.key);
            s.cited = countValid(s);
            const b = bibOut(s);
            return { bibliography: b.text, bibliographyDetail: b.detail, citationCount: s.order.length };
        },

        // {key}: every cluster's current text in document order.
        citations(a) {
            const s = getSession(a.key);
            return { ids: s.order.slice(), citations: s.order.map(cid => textOf(s, cid)) };
        },

        close(a) {
            return { closed: sessions.delete(a.key) };
        },

        // {keep?}: drop all but the `keep` most recently used sessions (memory pressure).
        evict(a) {
            const keep = Number.isFinite(a.keep) && a.keep >= 0 ? Math.floor(a.keep) : 0;
            const before = sessions.size;
            evictOver(keep);
            return { evicted: before - sessions.size, remaining: sessions.size };
        },

        stats() {
            return { sessions: sessions.size, cap: sessionCap, keys: Array.from(sessions.keys()) };
        },
    };

    // After clusters were removed (or emptied) around old position `at`, process the first
    // remaining citeable cluster at or after it (else the last one) with the new context, so
    // citeproc drops the gone citations and renumbers. No citeable cluster left: reset.
    function reprocessNear(s, at, prevOrder) {
        const anchor = prevOrder ? prevOrder.slice(at).find(cid => s.order.indexOf(cid) >= 0) : null;
        let pos = anchor ? s.order.indexOf(anchor) : -1;
        let target = -1;
        for (let i = Math.max(pos, 0); i < s.order.length; i++) {
            if (hasValid(s, s.clusters.get(s.order[i]))) {
                target = i;
                break;
            }
        }
        if (target < 0) {
            for (let i = s.order.length - 1; i >= 0; i--) {
                if (hasValid(s, s.clusters.get(s.order[i]))) {
                    target = i;
                    break;
                }
            }
        }
        if (target < 0) {
            s.engine.updateUncitedItems([]);
            s.engine.restoreProcessorState([]);
            s.texts = new Map();
            if (s.uncited.length) s.engine.updateUncitedItems(s.uncited.filter(id => s.items[id]));
            s.cited = 0;
            return;
        }
        processAt(s, target);
        s.cited = countValid(s);
    }

    globalThis.__znSession = function(op, argsJson) {
        const fn = ops[op];
        if (!fn) throw codeError("ZN_SESSION_BAD", "unknown session operation " + op);
        const a = argsJson ? JSON.parse(argsJson) : {};
        if (op !== "stats" && op !== "evict" && (typeof a.key !== "string" || !a.key)) {
            throw codeError("ZN_SESSION_BAD", "key is required");
        }
        try {
            return JSON.stringify(fn(a));
        } catch (err) {
            const msg = (err && err.message) ? err.message : String(err);
            if (/^ZN_SESSION_(MISSING|STALE|BAD)/.test(msg)) {
                // A stale request leaves the session in an unknown state: drop it.
                if (!/^ZN_SESSION_MISSING/.test(msg) && a.key) sessions.delete(a.key);
                throw err;
            }
            if (a.key) sessions.delete(a.key);
            throw new Error("citeproc-js error: " + msg + "\n" + ((err && err.stack) || ""));
        }
    };

    // Memory pressure: the host's engine-cache clear also drops all but the newest session.
    const clearEngines = globalThis.__znClearEngines;
    globalThis.__znClearEngines = function() {
        if (typeof clearEngines === "function") clearEngines();
        evictOver(1);
    };
})();
