delete globalThis.$262;

(function(global) {
    "use strict";

    // ---------------- Session State ----------------
    const __state = {
        translatorId: "",
        translatorLabel: "",
        url: "",
        html: "",
        doc: null,
        detectedType: null,
        items: [],
        choices: [],
        selectedKeys: null,
        ioBuffer: "",
        ioPos: 0,
        exportItems: [],
        exportCollections: [],
        exportOutput: "",
        displayOptions: {},
        searchItem: null,
        logs: [],
        error: null,
        doneCalled: false,
        pendingCode: "",
    };

    function __log(msg) {
        if (__state.logs.length < 200) {
            try {
                const line = typeof msg === "string" ? msg.slice(0, 500) : String(msg).slice(0, 500);
                __state.logs.push(line);
                if (typeof global.__zn_log === "function") {
                    global.__zn_log(line);
                }
            } catch (_) {}
        }
    }

    global.console = {
        log: function() { __log(Array.prototype.slice.call(arguments).join(" ")); },
        info: function() { __log(Array.prototype.slice.call(arguments).join(" ")); },
        warn: function() { __log(Array.prototype.slice.call(arguments).join(" ")); },
        error: function() { __log(Array.prototype.slice.call(arguments).join(" ")); },
        debug: function() { __log(Array.prototype.slice.call(arguments).join(" ")); },
    };

    global.exports = {};

    if (typeof global.TextEncoder !== "function") {
        global.TextEncoder = class TextEncoder {
            encode(input) {
                const str = String(input == null ? "" : input);
                let byteLen = 0;
                for (let i = 0; i < str.length; i++) {
                    let cp = str.charCodeAt(i);
                    if (cp >= 0xd800 && cp <= 0xdbff && i + 1 < str.length) {
                        const lo = str.charCodeAt(++i);
                        cp = 0x10000 + ((cp - 0xd800) << 10) + (lo - 0xdc00);
                    }
                    if (cp < 0x80) byteLen += 1;
                    else if (cp < 0x800) byteLen += 2;
                    else if (cp < 0x10000) byteLen += 3;
                    else byteLen += 4;
                }
                const out = new Uint8Array(new ArrayBuffer(byteLen));
                let pos = 0;
                for (let i = 0; i < str.length; i++) {
                    let cp = str.charCodeAt(i);
                    if (cp >= 0xd800 && cp <= 0xdbff && i + 1 < str.length) {
                        const lo = str.charCodeAt(++i);
                        cp = 0x10000 + ((cp - 0xd800) << 10) + (lo - 0xdc00);
                    }
                    if (cp < 0x80) {
                        out[pos++] = cp;
                    } else if (cp < 0x800) {
                        out[pos++] = 0xc0 | (cp >> 6);
                        out[pos++] = 0x80 | (cp & 0x3f);
                    } else if (cp < 0x10000) {
                        out[pos++] = 0xe0 | (cp >> 12);
                        out[pos++] = 0x80 | ((cp >> 6) & 0x3f);
                        out[pos++] = 0x80 | (cp & 0x3f);
                    } else {
                        out[pos++] = 0xf0 | (cp >> 18);
                        out[pos++] = 0x80 | ((cp >> 12) & 0x3f);
                        out[pos++] = 0x80 | ((cp >> 6) & 0x3f);
                        out[pos++] = 0x80 | (cp & 0x3f);
                    }
                }
                return out;
            }
        };
    }
    if (typeof global.TextDecoder !== "function") {
        global.TextDecoder = class TextDecoder {
            constructor(label) { this.encoding = (label || "utf-8").toLowerCase(); }
            decode(buf) {
                if (!buf) return "";
                const u8 = buf instanceof Uint8Array
                    ? buf
                    : (buf instanceof ArrayBuffer
                        ? new Uint8Array(buf)
                        : (buf.buffer instanceof ArrayBuffer
                            ? new Uint8Array(buf.buffer, buf.byteOffset || 0, buf.byteLength || buf.length || 0)
                            : new Uint8Array(buf)));
                if (this.encoding.indexOf("iso-8859-1") !== -1 || this.encoding.indexOf("latin") !== -1) {
                    let s = "";
                    for (let i = 0; i < u8.length; i++) s += String.fromCharCode(u8[i]);
                    return s;
                }
                let out = "", i = 0;
                while (i < u8.length) {
                    const b0 = u8[i++];
                    if (b0 < 0x80) out += String.fromCharCode(b0);
                    else if ((b0 & 0xe0) === 0xc0 && i < u8.length) {
                        out += String.fromCharCode(((b0 & 0x1f) << 6) | (u8[i++] & 0x3f));
                    } else if ((b0 & 0xf0) === 0xe0 && i + 1 < u8.length) {
                        out += String.fromCharCode(((b0 & 0x0f) << 12) | ((u8[i++] & 0x3f) << 6) | (u8[i++] & 0x3f));
                    } else if ((b0 & 0xf8) === 0xf0 && i + 2 < u8.length) {
                        const cp = ((b0 & 0x07) << 18) | ((u8[i++] & 0x3f) << 12) | ((u8[i++] & 0x3f) << 6) | (u8[i++] & 0x3f);
                        out += String.fromCodePoint(cp);
                    } else {
                        out += "\ufffd";
                    }
                }
                return out;
            }
        };
    }

    // ---------------- Base64 helpers ----------------
    const B64_CHARS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=";
    global.btoa = function(input) {
        const str = String(input);
        let output = "";
        for (let i = 0; i < str.length; i += 3) {
            const a = str.charCodeAt(i) & 0xff;
            const b = i + 1 < str.length ? (str.charCodeAt(i + 1) & 0xff) : NaN;
            const c = i + 2 < str.length ? (str.charCodeAt(i + 2) & 0xff) : NaN;
            const e1 = a >> 2;
            const e2 = ((a & 3) << 4) | (isNaN(b) ? 0 : (b >> 4));
            const e3 = isNaN(b) ? 64 : (((b & 15) << 2) | (isNaN(c) ? 0 : (c >> 6)));
            const e4 = isNaN(c) ? 64 : (c & 63);
            output += B64_CHARS.charAt(e1) + B64_CHARS.charAt(e2) + B64_CHARS.charAt(e3) + B64_CHARS.charAt(e4);
        }
        return output;
    };
    global.atob = function(input) {
        const str = String(input).replace(/[^A-Za-z0-9+/=]/g, "");
        let output = "";
        for (let i = 0; i < str.length; i += 4) {
            const e1 = B64_CHARS.indexOf(str.charAt(i));
            const e2 = B64_CHARS.indexOf(str.charAt(i + 1));
            const e3 = B64_CHARS.indexOf(str.charAt(i + 2));
            const e4 = B64_CHARS.indexOf(str.charAt(i + 3));
            const a = (e1 << 2) | (e2 >> 4);
            const b = ((e2 & 15) << 4) | (e3 >> 2);
            const c = ((e3 & 3) << 6) | e4;
            output += String.fromCharCode(a);
            if (e3 !== 64 && e3 !== -1) output += String.fromCharCode(b);
            if (e4 !== 64 && e4 !== -1) output += String.fromCharCode(c);
        }
        return output;
    };

    // Immediate timer shims (deterministic in synchronous/microtask execution)
    let __timerSeq = 1;
    global.setTimeout = function(fn) {
        const id = __timerSeq++;
        if (typeof fn === "function") {
            const args = Array.prototype.slice.call(arguments, 2);
            Promise.resolve().then(function() { fn.apply(undefined, args); });
        }
        return id;
    };
    global.clearTimeout = function() {};

    // ---------------- URL & URLSearchParams ----------------
    class URLSearchParams {
        constructor(init) {
            this._entries = [];
            if (typeof init === "string") {
                const s = init.startsWith("?") ? init.slice(1) : init;
                if (s) {
                    const parts = s.split("&");
                    for (let i = 0; i < parts.length; i++) {
                        if (!parts[i]) continue;
                        const eq = parts[i].indexOf("=");
                        const k = eq >= 0 ? parts[i].slice(0, eq) : parts[i];
                        const v = eq >= 0 ? parts[i].slice(eq + 1) : "";
                        this._entries.push([decodeURIComponent(k.replace(/\+/g, " ")), decodeURIComponent(v.replace(/\+/g, " "))]);
                    }
                }
            } else if (init && typeof init === "object") {
                if (Array.isArray(init)) {
                    for (const pair of init) this._entries.push([String(pair[0]), String(pair[1])]);
                } else if (init._entries) {
                    for (const pair of init._entries) this._entries.push([pair[0], pair[1]]);
                } else {
                    for (const k of Object.keys(init)) this._entries.push([k, String(init[k])]);
                }
            }
        }
        get(name) {
            for (const [k, v] of this._entries) if (k === name) return v;
            return null;
        }
        getAll(name) {
            return this._entries.filter(([k]) => k === name).map(([, v]) => v);
        }
        has(name) {
            return this._entries.some(([k]) => k === name);
        }
        set(name, value) {
            let replaced = false;
            this._entries = this._entries.filter(([k]) => {
                if (k !== name) return true;
                if (!replaced) { replaced = true; return true; }
                return false;
            });
            if (replaced) {
                for (const e of this._entries) if (e[0] === name) { e[1] = String(value); break; }
            } else {
                this._entries.push([String(name), String(value)]);
            }
        }
        append(name, value) { this._entries.push([String(name), String(value)]); }
        delete(name) { this._entries = this._entries.filter(([k]) => k !== name); }
        toString() {
            return this._entries.map(([k, v]) => encodeURIComponent(k) + "=" + encodeURIComponent(v)).join("&");
        }
        [Symbol.iterator]() { return this._entries[Symbol.iterator](); }
    }
    global.URLSearchParams = URLSearchParams;

    function parseUrlParts(raw, base) {
        let s = String(raw || "").trim();
        if (base && !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(s)) {
            const b = parseUrlParts(base);
            if (s.startsWith("//")) {
                s = b.protocol + s;
            } else if (s.startsWith("/")) {
                s = b.origin + s;
            } else if (s.startsWith("?")) {
                s = b.origin + b.pathname + s;
            } else if (s.startsWith("#")) {
                s = b.origin + b.pathname + b.search + s;
            } else {
                const dir = b.pathname.replace(/[^/]*$/, "");
                s = b.origin + (dir.startsWith("/") ? dir : "/" + dir) + s;
            }
        }
        const m = /^([a-zA-Z][a-zA-Z0-9+.-]*:)\/\/([^/?#]*)([^?#]*)(\?[^#]*)?(#.*)?$/.exec(s);
        if (!m) {
            return {
                href: s, protocol: "https:", host: "", hostname: "", port: "",
                pathname: s.startsWith("/") ? s : "/" + s, search: "", hash: "", origin: ""
            };
        }
        const protocol = m[1].toLowerCase();
        const auth = m[2] || "";
        const hostPort = auth.includes("@") ? auth.slice(auth.lastIndexOf("@") + 1) : auth;
        let hostname = hostPort;
        let port = "";
        if (hostPort.startsWith("[")) {
            const end = hostPort.indexOf("]");
            if (end > 0) {
                hostname = hostPort.slice(0, end + 1);
                if (hostPort[end + 1] === ":") port = hostPort.slice(end + 2);
            }
        } else {
            const colon = hostPort.lastIndexOf(":");
            if (colon >= 0) {
                hostname = hostPort.slice(0, colon);
                port = hostPort.slice(colon + 1);
            }
        }
        const pathname = m[3] || "/";
        const search = m[4] || "";
        const hash = m[5] || "";
        const host = port ? (hostname + ":" + port) : hostname;
        const origin = protocol + "//" + host;
        return {
            href: origin + pathname + search + hash,
            protocol, host, hostname, port, pathname, search, hash, origin
        };
    }

    class URL {
        constructor(url, base) {
            const p = parseUrlParts(url, base);
            Object.assign(this, p);
            this.searchParams = new URLSearchParams(this.search);
        }
        toString() { return this.href; }
    }
    global.URL = URL;

    function resolveUrl(href, baseUrl) {
        if (!href) return "";
        const h = String(href).trim();
        if (!h || /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(h)) return h;
        if (!baseUrl) return h;
        return parseUrlParts(h, baseUrl).href;
    }

    // ---------------- HTML Entity Decoding ----------------
    const NAMED_ENTITIES = {
        amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: "\u00a0",
        ndash: "\u2013", mdash: "\u2014", lsquo: "\u2018", rsquo: "\u2019",
        ldquo: "\u201c", rdquo: "\u201d", copy: "\u00a9", reg: "\u00ae",
        hellip: "\u2026", bull: "\u2022", middot: "\u00b7", times: "\u00d7",
        plusmn: "\u00b1", deg: "\u00b0", micro: "\u00b5", para: "\u00b6",
        sect: "\u00a7", laquo: "\u00ab", raquo: "\u00bb",
    };
    function decodeEntities(str) {
        if (!str || str.indexOf("&") === -1) return String(str || "");
        return String(str).replace(/&(#x[0-9a-fA-F]+|#[0-9]+|[a-zA-Z]+);/g, function(m, ent) {
            if (ent[0] === "#") {
                const code = (ent[1] === "x" || ent[1] === "X")
                    ? parseInt(ent.slice(2), 16)
                    : parseInt(ent.slice(1), 10);
                if (!isNaN(code) && code >= 0 && code <= 0x10ffff) {
                    try { return String.fromCodePoint(code); } catch (_) { return m; }
                }
                return m;
            }
            const named = NAMED_ENTITIES[ent];
            return named !== undefined ? named : m;
        });
    }

    function escapeHtml(str) {
        return String(str || "")
            .replace(/&/g, "&amp;")
            .replace(/</g, "&lt;")
            .replace(/>/g, "&gt;")
            .replace(/"/g, "&quot;");
    }

    // ---------------- Lightweight DOM Implementation ----------------
    const NodeFilter = {
        SHOW_ALL: 0xFFFFFFFF,
        SHOW_ELEMENT: 1,
        SHOW_TEXT: 4,
        SHOW_COMMENT: 128,
        FILTER_ACCEPT: 1,
        FILTER_REJECT: 2,
        FILTER_SKIP: 3,
    };
    global.NodeFilter = NodeFilter;

    const XPathResult = {
        ANY_TYPE: 0,
        NUMBER_TYPE: 1,
        STRING_TYPE: 2,
        BOOLEAN_TYPE: 3,
        UNORDERED_NODE_ITERATOR_TYPE: 4,
        ORDERED_NODE_ITERATOR_TYPE: 5,
        UNORDERED_NODE_SNAPSHOT_TYPE: 6,
        ORDERED_NODE_SNAPSHOT_TYPE: 7,
        ANY_UNORDERED_NODE_TYPE: 8,
        FIRST_ORDERED_NODE_TYPE: 9,
    };
    global.XPathResult = XPathResult;

    class ClassList {
        constructor(el) { this._el = el; }
        _list() {
            const c = this._el.getAttribute("class") || "";
            return c.trim() ? c.trim().split(/\s+/) : [];
        }
        get length() { return this._list().length; }
        contains(cls) { return this._list().indexOf(cls) !== -1; }
        add() {
            const list = this._list();
            for (let i = 0; i < arguments.length; i++) {
                const c = String(arguments[i]);
                if (c && list.indexOf(c) === -1) list.push(c);
            }
            this._el.setAttribute("class", list.join(" "));
        }
        remove() {
            let list = this._list();
            for (let i = 0; i < arguments.length; i++) {
                const c = String(arguments[i]);
                list = list.filter(x => x !== c);
            }
            this._el.setAttribute("class", list.join(" "));
        }
        toggle(cls) {
            if (this.contains(cls)) { this.remove(cls); return false; }
            this.add(cls); return true;
        }
        [Symbol.iterator]() { return this._list()[Symbol.iterator](); }
    }

    class Node {
        constructor(nodeType, nodeName, ownerDocument) {
            this.nodeType = nodeType;
            this.nodeName = nodeName;
            this.ownerDocument = ownerDocument || null;
            this.parentNode = null;
            this.childNodes = [];
            this._value = null;
        }
        get parentElement() {
            return (this.parentNode && this.parentNode.nodeType === 1) ? this.parentNode : null;
        }
        get firstChild() { return this.childNodes.length ? this.childNodes[0] : null; }
        get lastChild() { return this.childNodes.length ? this.childNodes[this.childNodes.length - 1] : null; }
        get children() { return this.childNodes.filter(n => n.nodeType === 1); }
        get firstElementChild() {
            for (let i = 0; i < this.childNodes.length; i++) {
                if (this.childNodes[i].nodeType === 1) return this.childNodes[i];
            }
            return null;
        }
        get lastElementChild() {
            for (let i = this.childNodes.length - 1; i >= 0; i--) {
                if (this.childNodes[i].nodeType === 1) return this.childNodes[i];
            }
            return null;
        }
        get nextSibling() {
            if (!this.parentNode) return null;
            const list = this.parentNode.childNodes;
            const idx = list.indexOf(this);
            return (idx >= 0 && idx + 1 < list.length) ? list[idx + 1] : null;
        }
        get previousSibling() {
            if (!this.parentNode) return null;
            const list = this.parentNode.childNodes;
            const idx = list.indexOf(this);
            return idx > 0 ? list[idx - 1] : null;
        }
        get nextElementSibling() {
            let n = this.nextSibling;
            while (n) {
                if (n.nodeType === 1) return n;
                n = n.nextSibling;
            }
            return null;
        }
        get previousElementSibling() {
            let n = this.previousSibling;
            while (n) {
                if (n.nodeType === 1) return n;
                n = n.previousSibling;
            }
            return null;
        }
        get nodeValue() { return this._value; }
        set nodeValue(v) { this._value = v === null || v === undefined ? "" : String(v); }
        get data() { return this._value || ""; }
        set data(v) { this._value = v === null || v === undefined ? "" : String(v); }
        get textContent() {
            if (this.nodeType === 3 || this.nodeType === 2 || this.nodeType === 8) {
                return this._value || "";
            }
            let out = "";
            for (let i = 0; i < this.childNodes.length; i++) {
                const c = this.childNodes[i];
                if (c.nodeType !== 8) out += c.textContent;
            }
            return out;
        }
        set textContent(v) {
            if (this.nodeType === 3 || this.nodeType === 2 || this.nodeType === 8) {
                this._value = String(v);
                return;
            }
            this.childNodes = [];
            if (v !== null && v !== undefined && String(v) !== "") {
                const t = new Node(3, "#text", this.ownerDocument || (this.nodeType === 9 ? this : null));
                t._value = String(v);
                t.parentNode = this;
                this.childNodes.push(t);
            }
        }
        get innerText() {
            if (this.nodeType === 3 || this.nodeType === 2) return this._value || "";
            if (this.nodeType === 8) return "";
            let out = "";
            for (let i = 0; i < this.childNodes.length; i++) {
                const c = this.childNodes[i];
                if (c.nodeType === 1) {
                    const lt = c.localName;
                    if (lt === "script" || lt === "style" || lt === "noscript") continue;
                    out += c.innerText;
                } else if (c.nodeType === 3) {
                    out += c._value || "";
                }
            }
            return out;
        }
        set innerText(v) { this.textContent = v; }
        _coerceNode(item) {
            if (item && typeof item === "object" && typeof item.nodeType === "number") return item;
            const doc = this.ownerDocument || (this.nodeType === 9 ? this : null);
            const t = new Node(3, "#text", doc);
            t._value = String(item);
            return t;
        }
        appendChild(child) {
            if (child && child.nodeType === 11) {
                const kids = child.childNodes.slice();
                for (let i = 0; i < kids.length; i++) this.appendChild(kids[i]);
                return child;
            }
            if (child.parentNode) child.parentNode.removeChild(child);
            child.parentNode = this;
            this.childNodes.push(child);
            return child;
        }
        insertBefore(newNode, refNode) {
            if (!refNode) return this.appendChild(newNode);
            if (newNode && newNode.nodeType === 11) {
                const kids = newNode.childNodes.slice();
                for (let i = 0; i < kids.length; i++) this.insertBefore(kids[i], refNode);
                return newNode;
            }
            if (newNode.parentNode) newNode.parentNode.removeChild(newNode);
            const idx = this.childNodes.indexOf(refNode);
            if (idx === -1) return this.appendChild(newNode);
            newNode.parentNode = this;
            this.childNodes.splice(idx, 0, newNode);
            return newNode;
        }
        append() {
            for (let i = 0; i < arguments.length; i++) {
                this.appendChild(this._coerceNode(arguments[i]));
            }
        }
        prepend() {
            const first = this.firstChild;
            for (let i = 0; i < arguments.length; i++) {
                this.insertBefore(this._coerceNode(arguments[i]), first);
            }
        }
        before() {
            if (!this.parentNode) return;
            for (let i = 0; i < arguments.length; i++) {
                this.parentNode.insertBefore(this._coerceNode(arguments[i]), this);
            }
        }
        after() {
            if (!this.parentNode) return;
            const ref = this.nextSibling;
            for (let i = 0; i < arguments.length; i++) {
                this.parentNode.insertBefore(this._coerceNode(arguments[i]), ref);
            }
        }
        replaceWith() {
            const parent = this.parentNode;
            if (!parent) return;
            for (let i = 0; i < arguments.length; i++) {
                parent.insertBefore(this._coerceNode(arguments[i]), this);
            }
            parent.removeChild(this);
        }
        removeChild(child) {
            const idx = this.childNodes.indexOf(child);
            if (idx >= 0) {
                this.childNodes.splice(idx, 1);
                child.parentNode = null;
            }
            return child;
        }
        remove() {
            if (this.parentNode) this.parentNode.removeChild(this);
        }
        hasChildNodes() {
            return this.childNodes.length > 0;
        }
        contains(other) {
            let cur = other;
            while (cur) {
                if (cur === this) return true;
                cur = cur.parentNode;
            }
            return false;
        }
        cloneNode(deep) {
            let copy;
            if (this.nodeType === 1) {
                copy = new Element(this._rawTag, this.ownerDocument, this._isXml);
                for (const k of Object.keys(this._attrs)) copy._attrs[k] = this._attrs[k];
            } else {
                copy = new Node(this.nodeType, this.nodeName, this.ownerDocument);
                copy._value = this._value;
            }
            if (deep) {
                for (const c of this.childNodes) copy.appendChild(c.cloneNode(true));
            }
            return copy;
        }
    }
    Node.ELEMENT_NODE = 1;
    Node.ATTRIBUTE_NODE = 2;
    Node.TEXT_NODE = 3;
    Node.COMMENT_NODE = 8;
    Node.DOCUMENT_NODE = 9;
    global.Node = Node;

    class AttrNode extends Node {
        constructor(name, value, ownerElement, explicitNs) {
            super(2, name, ownerElement ? ownerElement.ownerDocument : null);
            this.name = name;
            this._value = String(value);
            this.ownerElement = ownerElement || null;
            const colon = name.indexOf(":");
            if (name === "xmlns") {
                this.prefix = null;
                this.localName = "xmlns";
                this.namespaceURI = "http://www.w3.org/2000/xmlns/";
            } else if (colon >= 0) {
                this.prefix = name.slice(0, colon);
                this.localName = name.slice(colon + 1);
                if (this.prefix === "xmlns") {
                    this.namespaceURI = "http://www.w3.org/2000/xmlns/";
                } else if (this.prefix === "xml") {
                    this.namespaceURI = "http://www.w3.org/XML/1998/namespace";
                } else if (explicitNs !== undefined) {
                    this.namespaceURI = explicitNs;
                } else {
                    this.namespaceURI = ownerElement ? ownerElement.lookupNamespaceURI(this.prefix) : null;
                }
            } else {
                this.prefix = null;
                this.localName = name;
                this.namespaceURI = explicitNs !== undefined ? explicitNs : null;
            }
        }
        get value() { return this._value; }
        set value(v) { this._value = String(v); }
    }

    class Element extends Node {
        constructor(rawTag, ownerDocument, isXml, explicitNs) {
            const cleanTag = String(rawTag || "div");
            const colon = cleanTag.indexOf(":");
            const prefix = colon >= 0 ? cleanTag.slice(0, colon) : null;
            const rawLocal = colon >= 0 ? cleanTag.slice(colon + 1) : cleanTag;
            const local = isXml ? rawLocal : rawLocal.toLowerCase();
            const nodeName = isXml ? cleanTag : cleanTag.toUpperCase();
            super(1, nodeName, ownerDocument);
            this._rawTag = cleanTag;
            this._isXml = !!isXml;
            this.tagName = nodeName;
            this.prefix = prefix;
            this.localName = local;
            this._explicitNs = explicitNs !== undefined ? explicitNs : null;
            this._attrs = Object.create(null);
            this._attrNs = Object.create(null);
            this._classList = null;
        }
        get namespaceURI() {
            if (this._explicitNs !== null) return this._explicitNs;
            if (!this._isXml) return "http://www.w3.org/1999/xhtml";
            return this.lookupNamespaceURI(this.prefix);
        }
        set namespaceURI(v) {
            this._explicitNs = v === undefined ? null : v;
        }
        lookupNamespaceURI(prefix) {
            if (prefix === "xml") return "http://www.w3.org/XML/1998/namespace";
            if (prefix === "xmlns") return "http://www.w3.org/2000/xmlns/";
            let cur = this;
            while (cur && cur.nodeType === 1) {
                if (!prefix) {
                    if (Object.prototype.hasOwnProperty.call(cur._attrs, "xmlns")) {
                        return cur._attrs["xmlns"] || null;
                    }
                    if (cur._explicitNs && !cur.prefix) return cur._explicitNs;
                } else {
                    const attrKey = "xmlns:" + prefix;
                    if (Object.prototype.hasOwnProperty.call(cur._attrs, attrKey)) {
                        return cur._attrs[attrKey] || null;
                    }
                    if (cur._explicitNs && cur.prefix === prefix) return cur._explicitNs;
                }
                cur = cur.parentNode;
            }
            return null;
        }
        getAttribute(name) {
            const key = this._isXml ? String(name) : String(name).toLowerCase();
            if (Object.prototype.hasOwnProperty.call(this._attrs, key)) return this._attrs[key];
            if (!this._isXml) {
                const lower = String(name).toLowerCase();
                if (Object.prototype.hasOwnProperty.call(this._attrs, lower)) return this._attrs[lower];
            }
            return null;
        }
        setAttribute(name, val) {
            const key = this._isXml ? String(name) : String(name).toLowerCase();
            this._attrs[key] = String(val);
        }
        hasAttribute(name) {
            return this.getAttribute(name) !== null;
        }
        removeAttribute(name) {
            const key = this._isXml ? String(name) : String(name).toLowerCase();
            delete this._attrs[key];
            delete this._attrNs[key];
        }
        getAttributeNS(ns, localName) {
            const wantNs = ns || null;
            const wantLocal = String(localName);
            for (const k of Object.keys(this._attrs)) {
                const colon = k.indexOf(":");
                const pref = colon >= 0 ? k.slice(0, colon) : null;
                const loc = colon >= 0 ? k.slice(colon + 1) : k;
                if (loc !== wantLocal) continue;
                let attrNs = null;
                if (Object.prototype.hasOwnProperty.call(this._attrNs, k)) attrNs = this._attrNs[k];
                else if (k === "xmlns" || pref === "xmlns") attrNs = "http://www.w3.org/2000/xmlns/";
                else if (pref === "xml") attrNs = "http://www.w3.org/XML/1998/namespace";
                else if (pref) attrNs = this.lookupNamespaceURI(pref);
                if (attrNs === wantNs) return this._attrs[k];
            }
            return null;
        }
        hasAttributeNS(ns, localName) {
            return this.getAttributeNS(ns, localName) !== null;
        }
        setAttributeNS(ns, qualifiedName, val) {
            const key = String(qualifiedName);
            this._attrs[key] = String(val);
            this._attrNs[key] = ns || null;
        }
        removeAttributeNS(ns, localName) {
            const wantNs = ns || null;
            const wantLocal = String(localName);
            for (const k of Object.keys(this._attrs)) {
                const colon = k.indexOf(":");
                const pref = colon >= 0 ? k.slice(0, colon) : null;
                const loc = colon >= 0 ? k.slice(colon + 1) : k;
                if (loc !== wantLocal) continue;
                let attrNs = Object.prototype.hasOwnProperty.call(this._attrNs, k)
                    ? this._attrNs[k]
                    : (pref ? this.lookupNamespaceURI(pref) : null);
                if (attrNs === wantNs) {
                    delete this._attrs[k];
                    delete this._attrNs[k];
                    return;
                }
            }
        }
        getAttributeNode(name) {
            const key = this._isXml ? String(name) : String(name).toLowerCase();
            if (Object.prototype.hasOwnProperty.call(this._attrs, key)) {
                return new AttrNode(
                    key,
                    this._attrs[key],
                    this,
                    Object.prototype.hasOwnProperty.call(this._attrNs, key) ? this._attrNs[key] : undefined
                );
            }
            return null;
        }
        getAttributeNodeNS(ns, localName) {
            const wantNs = ns || null;
            const wantLocal = String(localName);
            for (const k of Object.keys(this._attrs)) {
                const colon = k.indexOf(":");
                const pref = colon >= 0 ? k.slice(0, colon) : null;
                const loc = colon >= 0 ? k.slice(colon + 1) : k;
                if (loc !== wantLocal) continue;
                let attrNs = null;
                if (Object.prototype.hasOwnProperty.call(this._attrNs, k)) attrNs = this._attrNs[k];
                else if (k === "xmlns" || pref === "xmlns") attrNs = "http://www.w3.org/2000/xmlns/";
                else if (pref === "xml") attrNs = "http://www.w3.org/XML/1998/namespace";
                else if (pref) attrNs = this.lookupNamespaceURI(pref);
                if (attrNs === wantNs) {
                    return new AttrNode(k, this._attrs[k], this, attrNs);
                }
            }
            return null;
        }
        removeAttributeNode(attr) {
            if (attr && attr.name) {
                delete this._attrs[attr.name];
                delete this._attrNs[attr.name];
            }
            return attr;
        }
        getAttributeNames() {
            return Object.keys(this._attrs);
        }
        get attributes() {
            return Object.keys(this._attrs).map(k => new AttrNode(
                k,
                this._attrs[k],
                this,
                Object.prototype.hasOwnProperty.call(this._attrNs, k) ? this._attrNs[k] : undefined
            ));
        }
        get id() { return this.getAttribute("id") || ""; }
        set id(v) { this.setAttribute("id", v); }
        get className() { return this.getAttribute("class") || ""; }
        set className(v) { this.setAttribute("class", v); }
        get classList() {
            if (!this._classList) this._classList = new ClassList(this);
            return this._classList;
        }
        get href() {
            const raw = this.getAttribute("href");
            if (raw === null) return "";
            const base = this.ownerDocument ? this.ownerDocument.URL : "";
            return resolveUrl(raw, base);
        }
        set href(v) { this.setAttribute("href", v); }
        get src() {
            const raw = this.getAttribute("src");
            if (raw === null) return "";
            const base = this.ownerDocument ? this.ownerDocument.URL : "";
            return resolveUrl(raw, base);
        }
        get content() { return this.getAttribute("content") || ""; }
        get contents() { return this.getAttribute("contents") || ""; }
        get name() { return this.getAttribute("name") || ""; }
        get value() { return this.getAttribute("value") || ""; }
        get rel() { return this.getAttribute("rel") || ""; }
        get lang() { return this.getAttribute("lang") || ""; }
        get type() { return this.getAttribute("type") || ""; }
        get title() { return this.getAttribute("title") || ""; }
        get style() {
            const el = this;
            function parseStyle() {
                const map = Object.create(null);
                const raw = el.getAttribute("style") || "";
                const parts = raw.split(";");
                for (let i = 0; i < parts.length; i++) {
                    const idx = parts[i].indexOf(":");
                    if (idx === -1) continue;
                    const k = parts[i].slice(0, idx).trim().toLowerCase();
                    const v = parts[i].slice(idx + 1).trim();
                    if (k) map[k] = v;
                }
                return map;
            }
            function writeStyle(map) {
                const out = [];
                for (const k of Object.keys(map)) {
                    if (map[k] !== "" && map[k] !== null && map[k] !== undefined) {
                        out.push(k + ": " + map[k]);
                    }
                }
                if (out.length) el.setAttribute("style", out.join("; ") + ";");
                else el.removeAttribute("style");
            }
            function toKebab(prop) {
                return String(prop).replace(/[A-Z]/g, m => "-" + m.toLowerCase());
            }
            return new Proxy({}, {
                get: function(_t, prop) {
                    if (prop === "cssText") return el.getAttribute("style") || "";
                    if (prop === "getPropertyValue") return function(p) { return parseStyle()[String(p).toLowerCase()] || ""; };
                    if (prop === "setProperty") return function(p, v) { const m = parseStyle(); m[String(p).toLowerCase()] = String(v); writeStyle(m); };
                    if (prop === "removeProperty") return function(p) { const m = parseStyle(); const old = m[String(p).toLowerCase()] || ""; delete m[String(p).toLowerCase()]; writeStyle(m); return old; };
                    if (typeof prop !== "string") return undefined;
                    return parseStyle()[toKebab(prop)] || "";
                },
                set: function(_t, prop, val) {
                    if (prop === "cssText") { el.setAttribute("style", String(val || "")); return true; }
                    if (typeof prop !== "string") return true;
                    const m = parseStyle();
                    const k = toKebab(prop);
                    if (val === "" || val === null || val === undefined) delete m[k];
                    else m[k] = String(val);
                    writeStyle(m);
                    return true;
                }
            });
        }
        get dataset() {
            const out = {};
            for (const k of Object.keys(this._attrs)) {
                if (k.startsWith("data-")) {
                    const camel = k.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
                    out[camel] = this._attrs[k];
                }
            }
            return out;
        }
        get innerHTML() {
            let out = "";
            for (let i = 0; i < this.childNodes.length; i++) {
                out += serializeNode(this.childNodes[i]);
            }
            return out;
        }
        set innerHTML(html) {
            this.childNodes = [];
            const frag = parseDocument(String(html || ""), "", this._isXml, true);
            for (const c of frag.childNodes.slice()) this.appendChild(c);
        }
        get outerHTML() { return serializeNode(this); }
        matches(selector) { return matchesSelectorList(this, selector); }
        closest(selector) {
            let cur = this;
            while (cur && cur.nodeType === 1) {
                if (matchesSelectorList(cur, selector)) return cur;
                cur = cur.parentNode;
            }
            return null;
        }
        querySelector(selector) { return querySelectorFirst(this, selector); }
        querySelectorAll(selector) { return querySelectorAllNodes(this, selector); }
        getElementById(id) { return findById(this, id); }
        getElementsByTagName(tag) { return findByTagName(this, tag); }
        getElementsByTagNameNS(ns, tag) { return findByTagNameNS(this, ns, tag); }
        getElementsByName(name) { return findByAttr(this, "name", name); }
        getElementsByClassName(cls) { return findByClassName(this, cls); }
    }
    global.Element = Element;
    global.HTMLElement = Element;

    class Document extends Node {
        constructor(url, isXml) {
            super(9, "#document", null);
            this.ownerDocument = this;
            this._isXml = !!isXml;
            this.URL = String(url || "");
            this.documentURI = this.URL;
            this.location = new URL(this.URL || "https://example.org/");
            this.documentElement = null;
            this.head = null;
            this.body = null;
            this.implementation = {
                createDocument: function(ns, qualifiedName) {
                    const d = new Document("", true);
                    if (qualifiedName) {
                        const root = d.createElementNS(ns, qualifiedName);
                        if (ns) {
                            const colon = qualifiedName.indexOf(":");
                            if (colon >= 0) root.setAttribute("xmlns:" + qualifiedName.slice(0, colon), ns);
                            else root.setAttribute("xmlns", ns);
                        }
                        d.appendChild(root);
                        d.documentElement = root;
                    }
                    return d;
                },
                createHTMLDocument: function(title) {
                    return parseDocument("<html><head><title>" + escapeHtml(title || "") + "</title></head><body></body></html>", "", false, false);
                }
            };
        }
        get title() {
            const t = this.querySelector("title");
            return t ? t.textContent.trim() : "";
        }
        set title(v) {
            let t = this.querySelector("title");
            if (!t && this.head) {
                t = this.createElement("title");
                this.head.appendChild(t);
            }
            if (t) t.textContent = String(v);
        }
        lookupNamespaceURI(prefix) {
            return this.documentElement ? this.documentElement.lookupNamespaceURI(prefix) : null;
        }
        createNSResolver(node) {
            const target = node || this.documentElement || this;
            return {
                lookupNamespaceURI: function(prefix) {
                    if (target && typeof target.lookupNamespaceURI === "function") {
                        return target.lookupNamespaceURI(prefix);
                    }
                    return null;
                }
            };
        }
        createElement(tag) { return new Element(tag, this, this._isXml); }
        createElementNS(ns, qualifiedName) { return new Element(qualifiedName, this, true, ns || null); }
        createTextNode(text) {
            const n = new Node(3, "#text", this);
            n._value = String(text);
            return n;
        }
        createComment(text) {
            const n = new Node(8, "#comment", this);
            n._value = String(text);
            return n;
        }
        createDocumentFragment() {
            return new Node(11, "#document-fragment", this);
        }
        importNode(node, deep) {
            const copy = node.cloneNode(!!deep);
            copy.ownerDocument = this;
            return copy;
        }
        querySelector(selector) { return querySelectorFirst(this, selector); }
        querySelectorAll(selector) { return querySelectorAllNodes(this, selector); }
        getElementById(id) { return findById(this, id); }
        getElementsByTagName(tag) { return findByTagName(this, tag); }
        getElementsByTagNameNS(ns, tag) { return findByTagNameNS(this, ns, tag); }
        getElementsByName(name) { return findByAttr(this, "name", name); }
        getElementsByClassName(cls) { return findByClassName(this, cls); }
        evaluate(expr, contextNode, nsResolver, type, _result) {
            return evaluateXPath(this, expr, contextNode || this, nsResolver, type);
        }
        createTreeWalker(root, whatToShow) {
            const show = (whatToShow === undefined || whatToShow === null) ? NodeFilter.SHOW_ALL : whatToShow;
            const list = [];
            function walk(node) {
                for (let i = 0; i < node.childNodes.length; i++) {
                    const c = node.childNodes[i];
                    if ((c.nodeType === 1 && (show & 1)) ||
                        (c.nodeType === 3 && (show & 4)) ||
                        (c.nodeType === 8 && (show & 128))) {
                        list.push(c);
                    }
                    if (c.childNodes && c.childNodes.length) walk(c);
                }
            }
            if (root) walk(root);
            let idx = -1;
            return {
                root: root,
                currentNode: root,
                nextNode: function() {
                    idx++;
                    if (idx < list.length) {
                        this.currentNode = list[idx];
                        return this.currentNode;
                    }
                    return null;
                }
            };
        }
    }
    global.Document = Document;

    const VOID_TAGS = new Set([
        "area","base","br","col","embed","hr","img","input",
        "link","meta","param","source","track","wbr"
    ]);
    const RAW_TEXT_TAGS = new Set(["script", "style", "textarea", "title"]);

    function serializeNode(node, inheritedNs) {
        if (!node) return "";
        if (node.nodeType === 3) return escapeHtml(node._value || "");
        if (node.nodeType === 8) return "<!--" + (node._value || "") + "-->";
        if (node.nodeType === 1) {
            const tag = node._isXml ? node._rawTag : node.localName;
            let s = "<" + tag;
            let nextInherited = inheritedNs || Object.create(null);
            if (node._isXml) {
                nextInherited = Object.assign(Object.create(null), nextInherited);
                const elNs = node.namespaceURI || null;
                const nsAttrKey = node.prefix ? ("xmlns:" + node.prefix) : "xmlns";
                if (elNs && !Object.prototype.hasOwnProperty.call(node._attrs, nsAttrKey) && nextInherited[nsAttrKey] !== elNs) {
                    s += " " + nsAttrKey + '="' + escapeHtml(elNs) + '"';
                    nextInherited[nsAttrKey] = elNs;
                }
                for (const k of Object.keys(node._attrs)) {
                    if (k === "xmlns" || k.startsWith("xmlns:")) {
                        nextInherited[k] = node._attrs[k];
                    }
                }
            }
            for (const k of Object.keys(node._attrs)) {
                s += " " + k + '="' + escapeHtml(node._attrs[k]) + '"';
            }
            if (!node._isXml && VOID_TAGS.has(node.localName)) {
                return s + ">";
            }
            if (node._isXml && node.childNodes.length === 0) {
                return s + "/>";
            }
            s += ">";
            for (let i = 0; i < node.childNodes.length; i++) {
                s += serializeNode(node.childNodes[i], nextInherited);
            }
            return s + "</" + tag + ">";
        }
        let out = "";
        for (let i = 0; i < node.childNodes.length; i++) out += serializeNode(node.childNodes[i], inheritedNs);
        return out;
    }

    global.XMLSerializer = class XMLSerializer {
        serializeToString(node) { return serializeNode(node); }
    };

    // ---------------- Native (html5ever) HTML parse ----------------
    // The host function `__zn_parse_html_native(html)` parses a page with html5ever and transfers
    // `[ops, strings]` directly into QuickJS (zero JSON): `ops` is an `Int32Array` of document-order
    // opcodes and `strings` is a deduplicated string table indexed by `ops`:
    //   1, tagIdx, n, k1Idx, v1Idx, ... kNIdx, vNIdx   open an element
    //   0                                               close the innermost open element
    //   2, textIdx                                      text node
    //   3, commentIdx                                   comment node
    // It returns `null` when it cannot serve the call; the JavaScript parser below then runs.
    const NATIVE_OPS_CACHE_MIN_CHARS = 4096;
    const NATIVE_OPS_CACHE_MAX_CHARS = 2000000;
    // The `[ops, strings]` IR of the last large page. Candidate translators run one after another on
    // the same page, and each new session gets a fresh DOM built from this IR (a translator may
    // mutate its DOM, so DOM objects are never shared between sessions).
    let __nativeOpsCache = null;

    function nativeHtmlOps(src) {
        const host = global.__zn_parse_html_native;
        if (typeof host !== "function") return null;
        if (__nativeOpsCache !== null && __nativeOpsCache.src === src) return __nativeOpsCache.ir;
        let ir = null;
        try {
            const raw = host(src);
            if (Array.isArray(raw) && raw.length === 2 && raw[0] instanceof Int32Array && Array.isArray(raw[1])) {
                ir = raw;
            }
        } catch (_) {
            ir = null;
        }
        if (ir !== null && src.length >= NATIVE_OPS_CACHE_MIN_CHARS && src.length <= NATIVE_OPS_CACHE_MAX_CHARS) {
            __nativeOpsCache = { src: src, ir: ir };
        }
        return ir;
    }

    // Replays `[ops, strings]` as the children of `doc`.
    function replayDomOps(doc, ops, strings) {
        const stack = [doc];
        let top = doc;
        let i = 0;
        const n = ops.length;
        while (i < n) {
            const op = ops[i++];
            if (op === 1) {
                const el = new Element(strings[ops[i++]], doc, false);
                let na = ops[i++];
                const attrs = el._attrs;
                while (na-- > 0) {
                    attrs[strings[ops[i]]] = strings[ops[i + 1]];
                    i += 2;
                }
                el.parentNode = top;
                top.childNodes.push(el);
                stack.push(el);
                top = el;
            } else if (op === 0) {
                stack.pop();
                top = stack[stack.length - 1];
            } else {
                const t = new Node(op === 2 ? 3 : 8, op === 2 ? "#text" : "#comment", doc);
                t._value = strings[ops[i++]];
                t.parentNode = top;
                top.childNodes.push(t);
            }
        }
    }

    // A document whose tree is built from `html` on first use. Everything that reads or writes
    // the tree goes through `childNodes`, `documentElement`, `head` or `body`, so those four are
    // accessors until then; `url`, `location`, `createElement` and the like never parse. A
    // translator whose `detectWeb` only looks at the URL costs no parse at all.
    const LAZY_TREE_KEYS = ["childNodes", "documentElement", "head", "body"];
    function lazyHtmlDocument(html, url) {
        const doc = new Document(url || "", false);
        let pending = true;
        function materialize() {
            if (!pending) return;
            pending = false;
            for (const k of LAZY_TREE_KEYS) delete doc[k];
            doc.childNodes = [];
            doc.documentElement = null;
            doc.head = null;
            doc.body = null;
            parseDocument(html, url, false, false, doc);
        }
        for (const k of LAZY_TREE_KEYS) {
            Object.defineProperty(doc, k, {
                configurable: true,
                enumerable: true,
                get: function() { materialize(); return doc[k]; },
                set: function(v) { materialize(); doc[k] = v; },
            });
        }
        return doc;
    }

    // `<html><head></head><body></body></html>` without going through a parser.
    function blankHtmlDocument() {
        const doc = new Document("", false);
        const htmlEl = doc.createElement("html");
        doc.head = doc.createElement("head");
        doc.body = doc.createElement("body");
        htmlEl.appendChild(doc.head);
        htmlEl.appendChild(doc.body);
        doc.appendChild(htmlEl);
        doc.documentElement = htmlEl;
        return doc;
    }

    // ---------------- Iterative HTML / XML Parser ----------------
    // `intoDoc`: fill this (empty) Document instead of creating one.
    function parseDocument(input, url, isXml, fragmentOnly, intoDoc) {
        const doc = intoDoc || new Document(url || "", isXml);
        const src = String(input || "");
        const len = src.length;
        const stack = [doc];
        let i = 0;

        if (!isXml && !fragmentOnly) {
            const nativeIr = nativeHtmlOps(src);
            if (nativeIr !== null) {
                try {
                    replayDomOps(doc, nativeIr[0], nativeIr[1]);
                    i = len;
                } catch (_) {
                    // Start over with the JavaScript parser on an empty document.
                    doc.childNodes = [];
                }
            }
        }

        while (i < len) {
            const lt = src.indexOf("<", i);
            if (lt === -1) {
                const txt = src.slice(i);
                if (txt) {
                    const tn = doc.createTextNode(decodeEntities(txt));
                    stack[stack.length - 1].appendChild(tn);
                }
                break;
            }
            if (lt > i) {
                const txt = src.slice(i, lt);
                const tn = doc.createTextNode(decodeEntities(txt));
                stack[stack.length - 1].appendChild(tn);
            }
            i = lt;

            // Comments: <!-- ... -->
            if (src.startsWith("<!--", i)) {
                const end = src.indexOf("-->", i + 4);
                const close = end === -1 ? len : end + 3;
                const cn = new Node(8, "#comment", doc);
                cn._value = src.slice(i + 4, end === -1 ? len : end);
                stack[stack.length - 1].appendChild(cn);
                i = close;
                continue;
            }
            // CDATA: <![CDATA[ ... ]]>
            if (src.startsWith("<![CDATA[", i)) {
                const end = src.indexOf("]]>", i + 9);
                const close = end === -1 ? len : end + 3;
                const tn = doc.createTextNode(src.slice(i + 9, end === -1 ? len : end));
                stack[stack.length - 1].appendChild(tn);
                i = close;
                continue;
            }
            // DOCTYPE / XML PI / declarations (handle DOCTYPE internal subset [...])
            if (src[i + 1] === "!" || src[i + 1] === "?") {
                if (src[i + 1] === "?" ) {
                    const endPi = src.indexOf("?>", i + 2);
                    i = endPi === -1 ? len : endPi + 2;
                    continue;
                }
                let k = i + 2;
                let inSubset = false;
                let quote = null;
                while (k < len) {
                    const ch = src[k];
                    if (quote) {
                        if (ch === quote) quote = null;
                    } else if (ch === '"' || ch === "'") {
                        quote = ch;
                    } else if (ch === "[") {
                        inSubset = true;
                    } else if (ch === "]") {
                        inSubset = false;
                    } else if (ch === ">" && !inSubset) {
                        k++;
                        break;
                    }
                    k++;
                }
                i = k;
                continue;
            }
            // Closing tag: </tag>
            if (src[i + 1] === "/") {
                const gt = src.indexOf(">", i + 2);
                const rawClose = src.slice(i + 2, gt === -1 ? len : gt).trim();
                const closeLower = rawClose.toLowerCase();
                let matched = false;
                if (isXml) {
                    for (let s = stack.length - 1; s >= 1; s--) {
                        if (stack[s]._rawTag === rawClose) {
                            stack.length = s;
                            matched = true;
                            break;
                        }
                    }
                }
                if (!matched) {
                    for (let s = stack.length - 1; s >= 1; s--) {
                        const el = stack[s];
                        if (el._rawTag.toLowerCase() === closeLower || el.localName.toLowerCase() === closeLower) {
                            stack.length = s;
                            break;
                        }
                    }
                }
                i = gt === -1 ? len : gt + 1;
                continue;
            }
            // Opening tag: <tag ...>
            let j = i + 1;
            while (j < len && /[A-Za-z0-9_:\-.]/.test(src[j])) j++;
            if (j === i + 1) {
                // Lone '<' not starting a tag
                const tn = doc.createTextNode("<");
                stack[stack.length - 1].appendChild(tn);
                i++;
                continue;
            }
            const tagName = src.slice(i + 1, j);
            const el = new Element(tagName, doc, isXml);

            // Parse attributes up to '>' or '/>'
            let selfClosing = false;
            while (j < len) {
                while (j < len && /\s/.test(src[j])) j++;
                if (j >= len) break;
                if (src[j] === ">") { j++; break; }
                if (src[j] === "/" && src[j + 1] === ">") { selfClosing = true; j += 2; break; }
                const aStart = j;
                while (j < len && !/[\s=\/>]/.test(src[j])) j++;
                const attrName = src.slice(aStart, j);
                if (!attrName) { j++; continue; }
                while (j < len && /\s/.test(src[j])) j++;
                let attrVal = "";
                if (src[j] === "=") {
                    j++;
                    while (j < len && /\s/.test(src[j])) j++;
                    if (src[j] === '"' || src[j] === "'") {
                        const q = src[j++];
                        const vStart = j;
                        while (j < len && src[j] !== q) j++;
                        attrVal = decodeEntities(src.slice(vStart, j));
                        if (j < len) j++;
                    } else {
                        const vStart = j;
                        while (j < len && !/[\s>]/.test(src[j])) j++;
                        attrVal = decodeEntities(src.slice(vStart, j));
                    }
                }
                el.setAttribute(attrName, attrVal);
            }

            const lowerTag = el.localName;
            // Implicitly close <p>, <li>, <dt>, <dd> when sibling opens in HTML mode
            if (!isXml && stack.length > 1) {
                const topTag = stack[stack.length - 1].localName;
                if ((lowerTag === "li" && topTag === "li") ||
                    ((lowerTag === "dt" || lowerTag === "dd") && (topTag === "dt" || topTag === "dd")) ||
                    (lowerTag === "p" && topTag === "p")) {
                    stack.pop();
                }
            }

            stack[stack.length - 1].appendChild(el);
            if (isXml) {
                // Freeze element and attribute namespaceURIs at parse time per W3C DOM spec
                // so mutations (e.g. RDFParser removing xmlns:* attributes) do not erase namespaces.
                el._explicitNs = el.lookupNamespaceURI(el.prefix);
                for (const ak of Object.keys(el._attrs)) {
                    const ac = ak.indexOf(":");
                    if (ak === "xmlns") {
                        el._attrNs[ak] = "http://www.w3.org/2000/xmlns/";
                    } else if (ac >= 0) {
                        const ap = ak.slice(0, ac);
                        if (ap === "xmlns") el._attrNs[ak] = "http://www.w3.org/2000/xmlns/";
                        else if (ap === "xml") el._attrNs[ak] = "http://www.w3.org/XML/1998/namespace";
                        else el._attrNs[ak] = el.lookupNamespaceURI(ap);
                    } else {
                        el._attrNs[ak] = null;
                    }
                }
            }
            i = j;

            if (!selfClosing && (isXml || !VOID_TAGS.has(lowerTag))) {
                if (!isXml && RAW_TEXT_TAGS.has(lowerTag)) {
                    const closeRe = new RegExp("<\\s*\\/\\s*" + lowerTag + "\\s*>", "i");
                    const rest = src.slice(i);
                    const cm = closeRe.exec(rest);
                    if (cm) {
                        const rawContent = rest.slice(0, cm.index);
                        if (rawContent) {
                            const tn = doc.createTextNode(lowerTag === "title" || lowerTag === "textarea" ? decodeEntities(rawContent) : rawContent);
                            el.appendChild(tn);
                        }
                        i += cm.index + cm[0].length;
                    } else {
                        const tn = doc.createTextNode(rest);
                        el.appendChild(tn);
                        i = len;
                    }
                } else {
                    stack.push(el);
                }
            }
        }

        if (!fragmentOnly) {
            if (isXml) {
                doc.documentElement = doc.firstElementChild;
            } else {
                let htmlEl = doc.children.find(c => c.localName === "html");
                if (!htmlEl) {
                    htmlEl = doc.createElement("html");
                    const existing = doc.childNodes.slice();
                    doc.childNodes = [];
                    doc.appendChild(htmlEl);
                    let headEl = null;
                    let bodyEl = null;
                    for (const n of existing) {
                        if (n.nodeType === 1 && n.localName === "head") headEl = n;
                        else if (n.nodeType === 1 && n.localName === "body") bodyEl = n;
                    }
                    if (!headEl) headEl = doc.createElement("head");
                    if (!bodyEl) bodyEl = doc.createElement("body");
                    htmlEl.appendChild(headEl);
                    htmlEl.appendChild(bodyEl);
                    for (const n of existing) {
                        if (n === headEl || n === bodyEl) continue;
                        if (n.nodeType === 1 && (n.localName === "meta" || n.localName === "link" || n.localName === "title" || n.localName === "base")) {
                            headEl.appendChild(n);
                        } else {
                            bodyEl.appendChild(n);
                        }
                    }
                }
                doc.documentElement = htmlEl;
                doc.head = htmlEl.children.find(c => c.localName === "head");
                if (!doc.head) {
                    doc.head = doc.createElement("head");
                    htmlEl.insertBefore(doc.head, htmlEl.firstChild);
                }
                doc.body = htmlEl.children.find(c => c.localName === "body");
                if (!doc.body) {
                    doc.body = doc.createElement("body");
                    htmlEl.appendChild(doc.body);
                }
            }
        }
        return doc;
    }

    global.DOMParser = class DOMParser {
        parseFromString(str, type) {
            const isXml = /xml/i.test(String(type || "")) && !/html/i.test(String(type || ""));
            return parseDocument(str, __state.url, isXml, false);
        }
    };

    // ---------------- DOM Traversal Helpers ----------------
    function walkElements(root, fn) {
        const stack = [];
        for (let i = root.childNodes.length - 1; i >= 0; i--) stack.push(root.childNodes[i]);
        while (stack.length) {
            const n = stack.pop();
            if (n.nodeType === 1) {
                if (fn(n) === false) return;
                for (let i = n.childNodes.length - 1; i >= 0; i--) stack.push(n.childNodes[i]);
            }
        }
    }

    function findById(root, id) {
        let found = null;
        walkElements(root, el => {
            if (el.getAttribute("id") === id) { found = el; return false; }
        });
        return found;
    }

    function findByTagName(root, tag) {
        const raw = String(tag || "");
        const wantLower = raw.toLowerCase();
        const isXml = !!(root && (root._isXml || (root.ownerDocument && root.ownerDocument._isXml)));
        const out = [];
        walkElements(root, el => {
            if (raw === "*") {
                out.push(el);
            } else if (isXml) {
                if (el._rawTag === raw || el.localName === raw) out.push(el);
            } else {
                if (el.localName === wantLower || el._rawTag.toLowerCase() === wantLower) out.push(el);
            }
        });
        return out;
    }

    function findByTagNameNS(root, ns, localName) {
        const wantNs = ns === undefined || ns === "" ? null : ns;
        const wantLocal = String(localName || "*");
        const out = [];
        walkElements(root, el => {
            const nsOk = wantNs === "*" || el.namespaceURI === wantNs;
            const localOk = wantLocal === "*" || el.localName === wantLocal || (!el._isXml && el.localName === wantLocal.toLowerCase());
            if (nsOk && localOk) out.push(el);
        });
        return out;
    }

    function findByAttr(root, attrName, val) {
        const out = [];
        walkElements(root, el => {
            if (el.getAttribute(attrName) === val) out.push(el);
        });
        return out;
    }

    function findByClassName(root, cls) {
        const wanted = String(cls || "").trim().split(/\s+/).filter(Boolean);
        if (!wanted.length) return [];
        const out = [];
        walkElements(root, el => {
            for (let i = 0; i < wanted.length; i++) {
                if (!el.classList.contains(wanted[i])) return;
            }
            out.push(el);
        });
        return out;
    }

    // ---------------- CSS Selector Engine ----------------
    function splitTopLevel(str, sepChar) {
        const out = [];
        let cur = "";
        let depthParen = 0;
        let depthBrack = 0;
        let quote = null;
        for (let i = 0; i < str.length; i++) {
            const ch = str[i];
            if (quote) {
                cur += ch;
                if (ch === "\\" && i + 1 < str.length) { cur += str[++i]; continue; }
                if (ch === quote) quote = null;
            } else {
                if (ch === '"' || ch === "'") { quote = ch; cur += ch; }
                else if (ch === "(") { depthParen++; cur += ch; }
                else if (ch === ")") { depthParen--; cur += ch; }
                else if (ch === "[") { depthBrack++; cur += ch; }
                else if (ch === "]") { depthBrack--; cur += ch; }
                else if (ch === sepChar && depthParen === 0 && depthBrack === 0) {
                    if (cur.trim()) out.push(cur.trim());
                    cur = "";
                } else {
                    cur += ch;
                }
            }
        }
        if (cur.trim()) out.push(cur.trim());
        return out;
    }

    function tokenizeComplexSelector(sel) {
        // Returns array of { compound, combinator } from left to right; last item has combinator = null
        const tokens = [];
        let i = 0;
        const len = sel.length;
        function skipWs() { while (i < len && /\s/.test(sel[i])) i++; }
        skipWs();
        while (i < len) {
            let compound = "";
            let depthParen = 0;
            let depthBrack = 0;
            let quote = null;
            while (i < len) {
                const ch = sel[i];
                if (quote) {
                    compound += ch;
                    if (ch === "\\" && i + 1 < len) { compound += sel[++i]; }
                    else if (ch === quote) quote = null;
                    i++;
                } else {
                    if (ch === '"' || ch === "'") { quote = ch; compound += ch; i++; }
                    else if (ch === "(") { depthParen++; compound += ch; i++; }
                    else if (ch === ")") { depthParen--; compound += ch; i++; }
                    else if (ch === "[") { depthBrack++; compound += ch; i++; }
                    else if (ch === "]") { depthBrack--; compound += ch; i++; }
                    else if (depthParen === 0 && depthBrack === 0 && (/[\s>+~]/.test(ch))) {
                        break;
                    } else {
                        compound += ch;
                        i++;
                    }
                }
            }
            let comb = null;
            let sawWs = false;
            while (i < len && /\s/.test(sel[i])) { sawWs = true; i++; }
            if (i < len && (sel[i] === ">" || sel[i] === "+" || sel[i] === "~")) {
                comb = sel[i++];
                skipWs();
            } else if (sawWs && i < len) {
                comb = " ";
            }
            if (compound) tokens.push({ compound: parseCompound(compound), combinator: comb });
        }
        return tokens;
    }

    function parseCompound(raw) {
        const spec = { tag: null, id: null, classes: [], attrs: [], pseudos: [] };
        let i = 0;
        const len = raw.length;
        if (i < len && !/[#.\[:]/.test(raw[i])) {
            const start = i;
            while (i < len && !/[#.\[:]/.test(raw[i])) i++;
            const t = raw.slice(start, i);
            if (t && t !== "*") spec.tag = t.toLowerCase();
        }
        while (i < len) {
            const ch = raw[i];
            if (ch === "#") {
                i++;
                const start = i;
                while (i < len && !/[#.\[:]/.test(raw[i])) i++;
                spec.id = raw.slice(start, i);
            } else if (ch === ".") {
                i++;
                const start = i;
                while (i < len && !/[#.\[:]/.test(raw[i])) i++;
                spec.classes.push(raw.slice(start, i));
            } else if (ch === "[") {
                i++;
                const start = i;
                let quote = null;
                while (i < len && (quote || raw[i] !== "]")) {
                    if (quote) {
                        if (raw[i] === quote) quote = null;
                    } else if (raw[i] === '"' || raw[i] === "'") {
                        quote = raw[i];
                    }
                    i++;
                }
                const inside = raw.slice(start, i).trim();
                if (raw[i] === "]") i++;
                const m = /^([^\s~|^$*=]+)\s*(?:([~|^$*]?=)\s*(?:"([^"]*)"|'([^']*)'|([^\s\]]+))(?:\s+([iIsS]))?)?$/.exec(inside);
                if (m) {
                    spec.attrs.push({
                        name: m[1],
                        op: m[2] || null,
                        val: m[3] !== undefined ? m[3] : (m[4] !== undefined ? m[4] : (m[5] !== undefined ? m[5] : null)),
                        ci: m[6] && m[6].toLowerCase() === "i",
                    });
                }
            } else if (ch === ":") {
                i++;
                if (raw[i] === ":") i++; // pseudo-element
                const start = i;
                while (i < len && /[A-Za-z0-9_-]/.test(raw[i])) i++;
                const pname = raw.slice(start, i).toLowerCase();
                let arg = null;
                if (raw[i] === "(") {
                    i++;
                    const aStart = i;
                    let depth = 1;
                    while (i < len && depth > 0) {
                        if (raw[i] === "(") depth++;
                        else if (raw[i] === ")") depth--;
                        if (depth > 0) i++;
                    }
                    arg = raw.slice(aStart, i).trim();
                    if (raw[i] === ")") i++;
                }
                spec.pseudos.push({ name: pname, arg });
            } else {
                i++;
            }
        }
        return spec;
    }

    function matchesCompound(el, spec) {
        if (!el || el.nodeType !== 1) return false;
        if (spec.tag !== null && el.localName.toLowerCase() !== spec.tag && el._rawTag.toLowerCase() !== spec.tag) return false;
        if (spec.id !== null && el.getAttribute("id") !== spec.id) return false;
        for (let i = 0; i < spec.classes.length; i++) {
            if (!el.classList.contains(spec.classes[i])) return false;
        }
        for (let i = 0; i < spec.attrs.length; i++) {
            const a = spec.attrs[i];
            const actual = el.getAttribute(a.name);
            if (actual === null) return false;
            if (a.op) {
                const lhs = a.ci ? actual.toLowerCase() : actual;
                const rhs = a.ci ? String(a.val).toLowerCase() : String(a.val);
                if (a.op === "=" && lhs !== rhs) return false;
                if (a.op === "^=" && (!rhs || !lhs.startsWith(rhs))) return false;
                if (a.op === "$=" && (!rhs || !lhs.endsWith(rhs))) return false;
                if (a.op === "*=" && (!rhs || lhs.indexOf(rhs) === -1)) return false;
                if (a.op === "~=" && lhs.split(/\s+/).indexOf(rhs) === -1) return false;
                if (a.op === "|=" && lhs !== rhs && !lhs.startsWith(rhs + "-")) return false;
            }
        }
        for (let i = 0; i < spec.pseudos.length; i++) {
            const p = spec.pseudos[i];
            if (p.name === "not" && p.arg) {
                if (matchesSelectorList(el, p.arg)) return false;
            } else if (p.name === "first-child") {
                if (!el.parentElement || el.parentElement.firstElementChild !== el) return false;
            } else if (p.name === "last-child") {
                if (!el.parentElement || el.parentElement.lastElementChild !== el) return false;
            } else if (p.name === "only-child") {
                if (!el.parentElement || el.parentElement.children.length !== 1) return false;
            } else if (p.name === "empty") {
                if (el.childNodes.length > 0) return false;
            } else if (p.name === "root") {
                if (!el.ownerDocument || el.ownerDocument.documentElement !== el) return false;
            } else if (p.name === "first-of-type") {
                if (!el.parentElement) return false;
                const same = el.parentElement.children.filter(c => c.localName === el.localName);
                if (same[0] !== el) return false;
            } else if (p.name === "last-of-type") {
                if (!el.parentElement) return false;
                const same = el.parentElement.children.filter(c => c.localName === el.localName);
                if (same[same.length - 1] !== el) return false;
            } else if (p.name === "nth-child" && p.arg) {
                if (!el.parentElement) return false;
                const idx = el.parentElement.children.indexOf(el) + 1;
                if (!matchesNth(idx, p.arg)) return false;
            } else if (p.name === "contains" && p.arg) {
                const needle = p.arg.replace(/^["']|["']$/g, "");
                if (el.textContent.indexOf(needle) === -1) return false;
            }
        }
        return true;
    }

    function matchesNth(index, expr) {
        const e = expr.trim().toLowerCase();
        if (e === "odd") return index % 2 === 1;
        if (e === "even") return index % 2 === 0;
        const num = parseInt(e, 10);
        if (!isNaN(num) && String(num) === e) return index === num;
        const m = /^([+-]?\d*)n(?:\s*([+-]\s*\d+))?$/.exec(e);
        if (!m) return false;
        const a = m[1] === "" || m[1] === "+" ? 1 : (m[1] === "-" ? -1 : parseInt(m[1], 10));
        const b = m[2] ? parseInt(m[2].replace(/\s+/g, ""), 10) : 0;
        if (a === 0) return index === b;
        return (index - b) % a === 0 && (index - b) / a >= 0;
    }

    function matchesTokens(el, tokens, idx) {
        if (!matchesCompound(el, tokens[idx].compound)) return false;
        if (idx === 0) return true;
        const comb = tokens[idx - 1].combinator;
        if (comb === ">") {
            return el.parentElement ? matchesTokens(el.parentElement, tokens, idx - 1) : false;
        }
        if (comb === " ") {
            let cur = el.parentElement;
            while (cur) {
                if (matchesTokens(cur, tokens, idx - 1)) return true;
                cur = cur.parentElement;
            }
            return false;
        }
        if (comb === "+") {
            return el.previousElementSibling ? matchesTokens(el.previousElementSibling, tokens, idx - 1) : false;
        }
        if (comb === "~") {
            let cur = el.previousElementSibling;
            while (cur) {
                if (matchesTokens(cur, tokens, idx - 1)) return true;
                cur = cur.previousElementSibling;
            }
            return false;
        }
        return false;
    }

    function matchesSelectorList(el, selector) {
        const parts = splitTopLevel(String(selector || ""), ",");
        for (let i = 0; i < parts.length; i++) {
            const tokens = tokenizeComplexSelector(parts[i]);
            if (tokens.length && matchesTokens(el, tokens, tokens.length - 1)) return true;
        }
        return false;
    }

    function querySelectorFirst(root, selector) {
        const list = splitTopLevel(String(selector || ""), ",").map(tokenizeComplexSelector).filter(t => t.length);
        if (!list.length) return null;
        let found = null;
        walkElements(root, el => {
            for (let i = 0; i < list.length; i++) {
                if (matchesTokens(el, list[i], list[i].length - 1)) {
                    found = el;
                    return false;
                }
            }
        });
        return found;
    }

    function querySelectorAllNodes(root, selector) {
        const list = splitTopLevel(String(selector || ""), ",").map(tokenizeComplexSelector).filter(t => t.length);
        const out = [];
        if (!list.length) return out;
        walkElements(root, el => {
            for (let i = 0; i < list.length; i++) {
                if (matchesTokens(el, list[i], list[i].length - 1)) {
                    out.push(el);
                    return;
                }
            }
        });
        return out;
    }

    // ---------------- XPath Evaluator ----------------
    function splitXPathUnion(expr) {
        return splitTopLevel(expr, "|");
    }

    function parseXPathSteps(branch) {
        const steps = [];
        let i = 0;
        const len = branch.length;
        function skipWs() { while (i < len && /\s/.test(branch[i])) i++; }
        skipWs();
        let fromRoot = false;
        if (branch.startsWith("//", i)) {
            fromRoot = true;
        } else if (branch[i] === "/") {
            fromRoot = true;
        }
        while (i < len) {
            let axis = "child";
            if (branch.startsWith("//", i)) {
                axis = "descendant";
                i += 2;
            } else if (branch[i] === "/") {
                axis = "child";
                i += 1;
            } else if (steps.length === 0) {
                if (branch.startsWith(".//", i)) {
                    axis = "descendant";
                    i += 3;
                } else if (branch.startsWith("./", i)) {
                    axis = "child";
                    i += 2;
                }
            }
            if (i >= len) break;
            if (branch.startsWith("..", i) && (i + 2 === len || branch[i + 2] === "/")) {
                steps.push({ axis: "parent", test: "..", predicates: [] });
                i += 2;
                continue;
            }
            if (branch[i] === "." && (i + 1 === len || branch[i + 1] === "/")) {
                steps.push({ axis: "self", test: ".", predicates: [] });
                i += 1;
                continue;
            }
            // Read node test (up to '/' or '[')
            const tStart = i;
            let depthParen = 0;
            while (i < len) {
                const ch = branch[i];
                if (ch === "(") depthParen++;
                else if (ch === ")") depthParen--;
                else if (depthParen === 0 && (ch === "/" || ch === "[")) break;
                i++;
            }
            let test = branch.slice(tStart, i).trim();
            if (test.includes("::")) {
                const parts = test.split("::");
                axis = parts[0].trim();
                test = parts[1].trim();
            }
            const predicates = [];
            while (i < len && branch[i] === "[") {
                i++;
                const pStart = i;
                let depth = 1;
                let quote = null;
                while (i < len && depth > 0) {
                    const ch = branch[i];
                    if (quote) {
                        if (ch === quote) quote = null;
                    } else {
                        if (ch === '"' || ch === "'") quote = ch;
                        else if (ch === "[") depth++;
                        else if (ch === "]") depth--;
                    }
                    if (depth > 0) i++;
                }
                predicates.push(branch.slice(pStart, i).trim());
                if (branch[i] === "]") i++;
            }
            if (test) steps.push({ axis, test, predicates });
        }
        return { fromRoot, steps };
    }

    function splitLogical(expr, op) {
        const re = new RegExp("\\s+" + op + "\\s+", "i");
        const parts = [];
        let depthParen = 0, depthBrack = 0, quote = null, last = 0;
        for (let i = 0; i < expr.length; i++) {
            const ch = expr[i];
            if (quote) { if (ch === quote) quote = null; continue; }
            if (ch === '"' || ch === "'") { quote = ch; continue; }
            if (ch === "(") depthParen++;
            else if (ch === ")") depthParen--;
            else if (ch === "[") depthBrack++;
            else if (ch === "]") depthBrack--;
            else if (depthParen === 0 && depthBrack === 0 && /\s/.test(ch)) {
                const sub = expr.slice(i);
                const m = re.exec(sub);
                if (m && m.index === 0) {
                    parts.push(expr.slice(last, i).trim());
                    i += m[0].length - 1;
                    last = i + 1;
                }
            }
        }
        parts.push(expr.slice(last).trim());
        return parts;
    }

    function resolveNsPrefix(nsResolver, prefix) {
        if (!prefix || !nsResolver) return null;
        if (typeof nsResolver === "function") return nsResolver(prefix) || null;
        if (typeof nsResolver.lookupNamespaceURI === "function") return nsResolver.lookupNamespaceURI(prefix) || null;
        return nsResolver[prefix] || null;
    }

    function getAttrWithNs(node, attrExpr, nsResolver) {
        if (!node || node.nodeType !== 1) return null;
        const colon = attrExpr.indexOf(":");
        if (colon >= 0) {
            const pref = attrExpr.slice(0, colon);
            const loc = attrExpr.slice(colon + 1);
            const uri = resolveNsPrefix(nsResolver, pref);
            if (uri) return node.getAttributeNS(uri, loc);
            if (pref === "xml") return node.getAttributeNS("http://www.w3.org/XML/1998/namespace", loc);
        }
        return node.getAttribute(attrExpr);
    }

    function evalXPathValues(expr, node, index1, total, nsResolver) {
        const e = expr.trim();
        if ((e.startsWith('"') && e.endsWith('"')) || (e.startsWith("'") && e.endsWith("'"))) {
            return { kind: "string", value: e.slice(1, -1) };
        }
        if (/^-?\d+(?:\.\d+)?$/.test(e)) return { kind: "number", value: Number(e) };
        if (e === "position()") return { kind: "number", value: index1 || 1 };
        if (e === "last()") return { kind: "number", value: total || 1 };
        if (e === "." || e === "text()") return { kind: "string", value: node.textContent || "" };
        if (e === "local-name()") return { kind: "string", value: node.localName || "" };
        if (e === "name()") return { kind: "string", value: node.nodeName || "" };
        if (e === "namespace-uri()") return { kind: "string", value: node.namespaceURI || "" };
        if (e.startsWith("@")) {
            const v = getAttrWithNs(node, e.slice(1), nsResolver);
            return v === null ? { kind: "nodeset", nodes: [] } : { kind: "nodeset", nodes: [new AttrNode(e.slice(1), v, node)] };
        }
        const fnMatch = /^([a-zA-Z_-]+)\(([\s\S]*)\)$/.exec(e);
        if (fnMatch) {
            const fn = fnMatch[1];
            const args = splitTopLevel(fnMatch[2], ",");
            if (fn === "local-name") {
                const sub = args.length ? evalXPathBranch(node.ownerDocument || node, node, args[0], nsResolver) : [node];
                return { kind: "string", value: sub.length ? (sub[0].localName || "") : "" };
            }
            if (fn === "name") {
                const sub = args.length ? evalXPathBranch(node.ownerDocument || node, node, args[0], nsResolver) : [node];
                return { kind: "string", value: sub.length ? (sub[0].nodeName || "") : "" };
            }
            if (fn === "namespace-uri") {
                const sub = args.length ? evalXPathBranch(node.ownerDocument || node, node, args[0], nsResolver) : [node];
                return { kind: "string", value: sub.length ? (sub[0].namespaceURI || "") : "" };
            }
            if (fn === "count") {
                const sub = args.length ? evalXPathBranch(node.ownerDocument || node, node, args[0], nsResolver) : [];
                return { kind: "number", value: sub.length };
            }
            if (fn === "boolean") {
                return { kind: "boolean", value: args.length ? evalXPathPredicate(args[0], node, index1, total, nsResolver) : false };
            }
            if (fn === "number") {
                const s = args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "");
                return { kind: "number", value: Number(s.trim()) };
            }
            if (fn === "normalize-space") {
                const s = args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "");
                return { kind: "string", value: s.trim().replace(/\s+/g, " ") };
            }
            if (fn === "string-length") {
                const s = args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "");
                return { kind: "number", value: s.length };
            }
            if (fn === "substring") {
                const s = String(evalXPathScalar(args[0] || "''", node, index1, total, nsResolver));
                const start = Math.round(evalXPathMath(args[1] || "1", node, index1, total, nsResolver)) - 1;
                if (args.length >= 3) {
                    const count = Math.round(evalXPathMath(args[2], node, index1, total, nsResolver));
                    return { kind: "string", value: s.substr(Math.max(0, start), Math.max(0, count)) };
                }
                return { kind: "string", value: s.slice(Math.max(0, start)) };
            }
            if (fn === "substring-before") {
                const s = String(evalXPathScalar(args[0] || "''", node, index1, total, nsResolver));
                const needle = String(evalXPathScalar(args[1] || "''", node, index1, total, nsResolver));
                const idx = s.indexOf(needle);
                return { kind: "string", value: idx === -1 ? "" : s.slice(0, idx) };
            }
            if (fn === "substring-after") {
                const s = String(evalXPathScalar(args[0] || "''", node, index1, total, nsResolver));
                const needle = String(evalXPathScalar(args[1] || "''", node, index1, total, nsResolver));
                const idx = s.indexOf(needle);
                return { kind: "string", value: idx === -1 ? "" : s.slice(idx + needle.length) };
            }
            if (fn === "translate") {
                const s = String(evalXPathScalar(args[0] || "''", node, index1, total, nsResolver));
                const from = String(evalXPathScalar(args[1] || "''", node, index1, total, nsResolver));
                const to = String(evalXPathScalar(args[2] || "''", node, index1, total, nsResolver));
                let out = "";
                for (let k = 0; k < s.length; k++) {
                    const idx = from.indexOf(s[k]);
                    if (idx === -1) out += s[k];
                    else if (idx < to.length) out += to[idx];
                }
                return { kind: "string", value: out };
            }
            if (fn === "concat") {
                return { kind: "string", value: args.map(a => String(evalXPathScalar(a, node, index1, total, nsResolver))).join("") };
            }
            if (fn === "string") {
                return { kind: "string", value: args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "") };
            }
        }
        // Fallback: evaluate relative XPath union against node
        const branches = splitXPathUnion(e);
        const nodes = [];
        for (let b = 0; b < branches.length; b++) {
            const sub = evalXPathBranch(node.ownerDocument || node, node, branches[b], nsResolver);
            for (let k = 0; k < sub.length; k++) nodes.push(sub[k]);
        }
        return { kind: "nodeset", nodes: nodes };
    }

    function evalXPathScalar(expr, node, index1, total, nsResolver) {
        const res = evalXPathValues(expr, node, index1, total, nsResolver);
        if (res.kind === "nodeset") {
            return res.nodes.length ? (res.nodes[0].textContent || "") : "";
        }
        return res.value;
    }

    function evalXPathMath(expr, node, index1, total, nsResolver) {
        const e = expr.trim();
        let depth = 0, quote = null;
        for (let i = e.length - 1; i >= 1; i--) {
            const ch = e[i];
            if (quote) { if (ch === quote) quote = null; continue; }
            if (ch === '"' || ch === "'") { quote = ch; continue; }
            if (ch === ")") depth++;
            else if (ch === "(") depth--;
            else if (depth === 0 && (ch === "+" || ch === "-")) {
                // Avoid splitting on '-' inside identifier/tag names like `following-sibling` or `string-length`
                const prev = e[i - 1];
                const next = e[i + 1];
                if (ch === "-" && /[A-Za-z0-9_]/.test(prev) && /[A-Za-z_]/.test(next)) continue;
                const lhs = evalXPathMath(e.slice(0, i), node, index1, total, nsResolver);
                const rhs = evalXPathMath(e.slice(i + 1), node, index1, total, nsResolver);
                return ch === "+" ? (lhs + rhs) : (lhs - rhs);
            }
        }
        return Number(evalXPathScalar(e, node, index1, total, nsResolver));
    }

    function compareXPathValues(lhs, rhs, op) {
        function cmpPair(a, b) {
            if (op === "=") return String(a) === String(b);
            if (op === "!=") return String(a) !== String(b);
            const na = Number(a), nb = Number(b);
            if (op === "<") return na < nb;
            if (op === "<=") return na <= nb;
            if (op === ">") return na > nb;
            if (op === ">=") return na >= nb;
            return false;
        }
        if (lhs.kind === "nodeset" && rhs.kind === "nodeset") {
            for (let i = 0; i < lhs.nodes.length; i++) {
                const a = lhs.nodes[i].textContent || "";
                for (let j = 0; j < rhs.nodes.length; j++) {
                    if (cmpPair(a, rhs.nodes[j].textContent || "")) return true;
                }
            }
            return false;
        }
        if (lhs.kind === "nodeset") {
            for (let i = 0; i < lhs.nodes.length; i++) {
                if (cmpPair(lhs.nodes[i].textContent || "", rhs.value)) return true;
            }
            return false;
        }
        if (rhs.kind === "nodeset") {
            for (let j = 0; j < rhs.nodes.length; j++) {
                if (cmpPair(lhs.value, rhs.nodes[j].textContent || "")) return true;
            }
            return false;
        }
        return cmpPair(lhs.value, rhs.value);
    }

    function evalXPathPredicate(pred, node, index1, total, nsResolver) {
        const p = pred.trim();
        if (!p) return true;
        if (/^\d+$/.test(p)) return index1 === parseInt(p, 10);
        if (p === "last()") return index1 === total;

        const orParts = splitLogical(p, "or");
        if (orParts.length > 1) return orParts.some(part => evalXPathPredicate(part, node, index1, total, nsResolver));
        const andParts = splitLogical(p, "and");
        if (andParts.length > 1) return andParts.every(part => evalXPathPredicate(part, node, index1, total, nsResolver));

        if (p.startsWith("(") && p.endsWith(")")) {
            // Only strip outer parens if they match each other (not `(a) and (b)` which was already split, or `(a)=(b)`)
            let d = 0, q = null, wrapsAll = true;
            for (let i = 0; i < p.length - 1; i++) {
                const ch = p[i];
                if (q) { if (ch === q) q = null; continue; }
                if (ch === '"' || ch === "'") { q = ch; continue; }
                if (ch === "(") d++;
                else if (ch === ")") { d--; if (d === 0) { wrapsAll = false; break; } }
            }
            if (wrapsAll) return evalXPathPredicate(p.slice(1, -1), node, index1, total, nsResolver);
        }
        if (/^not\(([\s\S]*)\)$/.test(p)) {
            return !evalXPathPredicate(p.slice(4, -1), node, index1, total, nsResolver);
        }

        // Comparison operators (=, !=, <=, >=, <, >) outside quotes/parens/brackets
        let depthParen = 0, depthBrack = 0, quote = null;
        for (let i = 0; i < p.length; i++) {
            const ch = p[i];
            if (quote) { if (ch === quote) quote = null; continue; }
            if (ch === '"' || ch === "'") { quote = ch; continue; }
            if (ch === "(") depthParen++;
            else if (ch === ")") depthParen--;
            else if (ch === "[") depthBrack++;
            else if (ch === "]") depthBrack--;
            else if (depthParen === 0 && depthBrack === 0) {
                if ((ch === "!" || ch === "<" || ch === ">") && p[i + 1] === "=") {
                    const op = ch + "=";
                    const lhs = evalXPathValues(p.slice(0, i), node, index1, total, nsResolver);
                    const rhs = evalXPathValues(p.slice(i + 2), node, index1, total, nsResolver);
                    return compareXPathValues(lhs, rhs, op);
                }
                if (ch === "=" || ch === "<" || ch === ">") {
                    const lhs = evalXPathValues(p.slice(0, i), node, index1, total, nsResolver);
                    const rhs = evalXPathValues(p.slice(i + 1), node, index1, total, nsResolver);
                    return compareXPathValues(lhs, rhs, ch);
                }
            }
        }

        const fnMatch = /^([a-zA-Z_-]+)\(([\s\S]*)\)$/.exec(p);
        if (fnMatch) {
            const fn = fnMatch[1];
            const args = splitTopLevel(fnMatch[2], ",");
            if (fn === "contains" && args.length >= 2) {
                const hay = String(evalXPathScalar(args[0], node, index1, total, nsResolver));
                const needle = String(evalXPathScalar(args[1], node, index1, total, nsResolver));
                return hay.indexOf(needle) !== -1;
            }
            if (fn === "starts-with" && args.length >= 2) {
                const hay = String(evalXPathScalar(args[0], node, index1, total, nsResolver));
                const needle = String(evalXPathScalar(args[1], node, index1, total, nsResolver));
                return hay.startsWith(needle);
            }
            if (fn === "ends-with" && args.length >= 2) {
                const hay = String(evalXPathScalar(args[0], node, index1, total, nsResolver));
                const needle = String(evalXPathScalar(args[1], node, index1, total, nsResolver));
                return hay.endsWith(needle);
            }
            if (fn === "boolean") {
                return args.length ? evalXPathPredicate(args[0], node, index1, total, nsResolver) : false;
            }
            if (fn === "string-length") {
                const s = args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "");
                return s.length > 0;
            }
            if (fn === "normalize-space") {
                const s = args.length ? String(evalXPathScalar(args[0], node, index1, total, nsResolver)) : (node.textContent || "");
                return s.trim().length > 0;
            }
        }

        if (p.startsWith("@")) {
            return getAttrWithNs(node, p.slice(1), nsResolver) !== null;
        }

        // Nested sub-path existence test (e.g. `a[contains(@id, "Abstract")]`)
        const matches = evalXPathBranch(node.ownerDocument || node, node, p, nsResolver);
        return matches.length > 0;
    }

    function matchesNodeTest(node, test, nsResolver, isXml) {
        if (test === "node()") return true;
        if (test === "text()") return node.nodeType === 3;
        if (test === "comment()") return node.nodeType === 8;
        if (node.nodeType !== 1) return false;
        if (test === "*") return true;
        const colon = test.indexOf(":");
        if (colon >= 0) {
            const pref = test.slice(0, colon);
            const loc = test.slice(colon + 1);
            const resolvedUri = resolveNsPrefix(nsResolver, pref);
            const localOk = loc === "*" || (isXml ? node.localName === loc : node.localName === loc.toLowerCase());
            if (!localOk) return false;
            if (resolvedUri !== null) {
                return node.namespaceURI === resolvedUri;
            }
            return node.prefix === pref;
        }
        if (isXml) {
            if (node.localName !== test) return false;
            // In XPath 1.0 over XML, unprefixed name tests match elements in no namespace
            return !node.namespaceURI;
        }
        const lower = test.toLowerCase();
        return node.localName === lower || node._rawTag.toLowerCase() === lower;
    }

    function evalXPathBranch(doc, contextNode, branch, nsResolver) {
        const isXml = !!(doc && doc._isXml);
        let expr = String(branch || "").trim();
        let current;
        let steps;

        if (expr.startsWith("(")) {
            // XPath 1.0 FilterExpr: '(' Expr ')' Predicate* (('/' | '//') RelativeLocationPath)?
            let depth = 0, quote = null, closeIdx = -1;
            for (let i = 0; i < expr.length; i++) {
                const ch = expr[i];
                if (quote) { if (ch === quote) quote = null; continue; }
                if (ch === '"' || ch === "'") { quote = ch; continue; }
                if (ch === "(") depth++;
                else if (ch === ")") {
                    depth--;
                    if (depth === 0) { closeIdx = i; break; }
                }
            }
            if (closeIdx > 0) {
                const inner = expr.slice(1, closeIdx).trim();
                const innerBranches = splitXPathUnion(inner);
                current = [];
                const seenInner = new Set();
                for (let b = 0; b < innerBranches.length; b++) {
                    const matched = evalXPathBranch(doc, contextNode, innerBranches[b], nsResolver);
                    for (let m = 0; m < matched.length; m++) {
                        if (!seenInner.has(matched[m])) {
                            seenInner.add(matched[m]);
                            current.push(matched[m]);
                        }
                    }
                }
                let pos = closeIdx + 1;
                while (pos < expr.length) {
                    while (pos < expr.length && /\s/.test(expr[pos])) pos++;
                    if (expr[pos] !== "[") break;
                    let bd = 0, bq = null, endBr = -1;
                    for (let j = pos; j < expr.length; j++) {
                        const ch = expr[j];
                        if (bq) { if (ch === bq) bq = null; continue; }
                        if (ch === '"' || ch === "'") { bq = ch; continue; }
                        if (ch === "[") bd++;
                        else if (ch === "]") {
                            bd--;
                            if (bd === 0) { endBr = j; break; }
                        }
                    }
                    if (endBr < 0) break;
                    const pred = expr.slice(pos + 1, endBr);
                    const total = current.length;
                    const filtered = [];
                    for (let ci = 0; ci < total; ci++) {
                        if (evalXPathPredicate(pred, current[ci], ci + 1, total, nsResolver)) {
                            filtered.push(current[ci]);
                        }
                    }
                    current = filtered;
                    pos = endBr + 1;
                }
                const rest = expr.slice(pos).trim();
                if (!rest) {
                    return current;
                }
                if (rest.startsWith("//")) {
                    steps = parseXPathSteps("." + rest).steps;
                } else if (rest.startsWith("/")) {
                    steps = parseXPathSteps(rest.slice(1)).steps;
                } else {
                    steps = [];
                }
            }
        }

        if (current === undefined) {
            const parsed = parseXPathSteps(expr);
            current = [parsed.fromRoot ? doc : contextNode];
            steps = parsed.steps;
        }

        for (let s = 0; s < steps.length; s++) {
            const step = steps[s];
            const next = [];
            const seen = new Set();

            function addUnique(n) {
                if (!seen.has(n)) { seen.add(n); next.push(n); }
            }

            for (let c = 0; c < current.length; c++) {
                const node = current[c];
                let candidates = [];

                if (step.axis === "parent" || step.test === "..") {
                    if (node.parentNode) candidates.push(node.parentNode);
                } else if (step.axis === "self" || step.test === ".") {
                    candidates.push(node);
                } else if (step.test.startsWith("@") || step.axis === "attribute") {
                    const attrName = step.test.startsWith("@") ? step.test.slice(1) : step.test;
                    if (node.nodeType === 1) {
                        if (attrName === "*") {
                            for (const k of Object.keys(node._attrs)) {
                                if (k === "xmlns" || k.startsWith("xmlns:")) continue;
                                candidates.push(new AttrNode(k, node._attrs[k], node));
                            }
                        } else {
                            const val = getAttrWithNs(node, attrName, nsResolver);
                            if (val !== null) candidates.push(new AttrNode(attrName, val, node));
                        }
                    }
                } else if (step.axis === "descendant" || step.axis === "descendant-or-self") {
                    const stack = [];
                    if (step.axis === "descendant-or-self" && matchesNodeTest(node, step.test, nsResolver, isXml)) {
                        candidates.push(node);
                    }
                    for (let k = node.childNodes.length - 1; k >= 0; k--) stack.push(node.childNodes[k]);
                    while (stack.length) {
                        const cur = stack.pop();
                        if (matchesNodeTest(cur, step.test, nsResolver, isXml)) candidates.push(cur);
                        if (cur.childNodes && cur.childNodes.length) {
                            for (let k = cur.childNodes.length - 1; k >= 0; k--) stack.push(cur.childNodes[k]);
                        }
                    }
                } else if (step.axis === "following-sibling") {
                    let sib = node.nextSibling;
                    while (sib) {
                        if (matchesNodeTest(sib, step.test, nsResolver, isXml)) candidates.push(sib);
                        sib = sib.nextSibling;
                    }
                } else if (step.axis === "preceding-sibling") {
                    let sib = node.previousSibling;
                    while (sib) {
                        if (matchesNodeTest(sib, step.test, nsResolver, isXml)) candidates.push(sib);
                        sib = sib.previousSibling;
                    }
                } else if (step.axis === "ancestor" || step.axis === "ancestor-or-self") {
                    let anc = step.axis === "ancestor-or-self" ? node : node.parentNode;
                    while (anc) {
                        if (matchesNodeTest(anc, step.test, nsResolver, isXml)) candidates.push(anc);
                        anc = anc.parentNode;
                    }
                } else {
                    // child axis
                    for (let k = 0; k < node.childNodes.length; k++) {
                        const child = node.childNodes[k];
                        if (matchesNodeTest(child, step.test, nsResolver, isXml)) candidates.push(child);
                    }
                }

                // Filter candidates through predicates in sequence
                for (let p = 0; p < step.predicates.length; p++) {
                    const pred = step.predicates[p];
                    const total = candidates.length;
                    const filtered = [];
                    for (let ci = 0; ci < total; ci++) {
                        if (evalXPathPredicate(pred, candidates[ci], ci + 1, total, nsResolver)) {
                            filtered.push(candidates[ci]);
                        }
                    }
                    candidates = filtered;
                }

                for (let ci = 0; ci < candidates.length; ci++) addUnique(candidates[ci]);
            }
            current = next;
        }
        return current;
    }

    function evaluateXPath(doc, expr, contextNode, nsResolver, resultType) {
        const trimmed = String(expr || "").trim();
        // Direct scalar/boolean/number XPath expressions (e.g. `count(...)`, `string(...)`, `local-name(...)`)
        if (resultType === XPathResult.NUMBER_TYPE || resultType === XPathResult.STRING_TYPE || resultType === XPathResult.BOOLEAN_TYPE) {
            const ctx = contextNode || doc;
            if (resultType === XPathResult.BOOLEAN_TYPE) {
                const bv = evalXPathPredicate(trimmed, ctx, 1, 1, nsResolver);
                return { resultType, snapshotLength: 0, snapshotItem: () => null, iterateNext: () => null, singleNodeValue: null, stringValue: String(bv), numberValue: bv ? 1 : 0, booleanValue: bv };
            }
            const sv = evalXPathScalar(trimmed, ctx, 1, 1, nsResolver);
            return { resultType, snapshotLength: 0, snapshotItem: () => null, iterateNext: () => null, singleNodeValue: null, stringValue: String(sv), numberValue: Number(sv), booleanValue: Boolean(sv) };
        }
        const branches = splitXPathUnion(trimmed);
        const nodes = [];
        const seen = new Set();
        for (let i = 0; i < branches.length; i++) {
            const matched = evalXPathBranch(doc, contextNode || doc, branches[i], nsResolver);
            for (let j = 0; j < matched.length; j++) {
                if (!seen.has(matched[j])) {
                    seen.add(matched[j]);
                    nodes.push(matched[j]);
                }
            }
        }
        let iterIdx = 0;
        const firstText = nodes.length ? (nodes[0].textContent || "") : "";
        return {
            resultType: resultType || XPathResult.ANY_TYPE,
            snapshotLength: nodes.length,
            snapshotItem: function(i) { return nodes[i] || null; },
            iterateNext: function() { return iterIdx < nodes.length ? nodes[iterIdx++] : null; },
            singleNodeValue: nodes.length ? nodes[0] : null,
            stringValue: firstText,
            numberValue: Number(firstText),
            booleanValue: nodes.length > 0,
        };
    }

    // ---------------- Zotero Utilities & Sandbox Globals ----------------
    const MINOR_WORDS = new Set([
        "a","an","and","as","at","but","by","en","for","if","in","nor","of","on","or","per","the","to","v","vs","via"
    ]);
    const MONTHS = {
        jan: "01", january: "01", feb: "02", february: "02", mar: "03", march: "03",
        apr: "04", april: "04", may: "05", jun: "06", june: "06",
        jul: "07", july: "07", aug: "08", august: "08", sep: "09", sept: "09", september: "09",
        oct: "10", october: "10", nov: "11", november: "11", dec: "12", december: "12",
    };

    function pad2(n) {
        const s = String(n);
        return s.length < 2 ? "0" + s : s;
    }

    function serializeCompletedItem(item) {
        const allowedObjects = { attachments: 1, creators: 1, tags: 1, notes: 1, relations: 1, seeAlso: 1 };
        const out = {};
        for (const k of Object.keys(item)) {
            if (k.startsWith("_")) continue;
            const v = item[k];
            if (typeof v === "function" || v === undefined || v === null || v === false || v === "") continue;
            if (k === "attachments" && Array.isArray(v)) {
                out.attachments = v.filter(Boolean).map(att => {
                    if (!att || typeof att !== "object") return att;
                    const clean = {};
                    for (const ak of Object.keys(att)) {
                        if (ak === "document") {
                            clean.url = clean.url || (att.document && (att.document.documentURI || att.document.URL)) || __state.url;
                            clean.mimeType = clean.mimeType || "text/html";
                            continue;
                        }
                        if (typeof att[ak] !== "function" && att[ak] !== undefined) clean[ak] = att[ak];
                    }
                    if (typeof clean.url === "string" && clean.url && __state.url) {
                        clean.url = resolveUrl(clean.url, __state.url);
                    }
                    return clean;
                });
            } else if (k === "creators" && Array.isArray(v)) {
                out.creators = v.filter(c => c && (c.firstName || c.lastName || c.name));
            } else if (k === "tags" && Array.isArray(v)) {
                const seenTags = Object.create(null);
                const cleanTags = [];
                for (let i = 0; i < v.length; i++) {
                    const t = v[i];
                    if (!t) continue;
                    const tagStr = typeof t === "string" ? t.trim() : (typeof t === "object" && (t.tag || t.name) ? String(t.tag || t.name).trim() : "");
                    if (!tagStr || seenTags[tagStr]) continue;
                    seenTags[tagStr] = true;
                    if (typeof t === "object") {
                        const copy = Object.assign({}, t);
                        copy.tag = tagStr;
                        delete copy.name;
                        cleanTags.push(copy);
                    } else {
                        cleanTags.push({ tag: tagStr });
                    }
                }
                out.tags = cleanTags;
            } else if (k === "notes" && Array.isArray(v)) {
                out.notes = v.filter(Boolean).map(n => typeof n === "object" ? n : { note: String(n) });
            } else if (typeof v === "string") {
                const trimmed = v.trim();
                if (trimmed) out[k] = trimmed;
            } else if (typeof v === "object" && !allowedObjects[k]) {
                const s = String(v).trim();
                if (s) out[k] = s;
            } else {
                out[k] = v;
            }
        }
        if (!out.creators) out.creators = [];
        if (!out.tags) out.tags = [];
        if (!out.notes) out.notes = [];
        if (!out.attachments) out.attachments = [];
        if (!out.seeAlso) out.seeAlso = [];

        if (!out.itemType && __state.mode === "web") {
            out.itemType = "webpage";
        }

        // Schema-driven base-field mapping (e.g. publicationTitle -> bookTitle/proceedingsTitle,
        // publisher -> university/institution, type -> thesisType/reportType) using Zotero.ItemFields.
        if (Zotero.ItemTypes && Zotero.ItemFields && out.itemType) {
            const typeId = Zotero.ItemTypes.getID(out.itemType);
            if (typeId) {
                const keys = Object.keys(out);
                for (let i = 0; i < keys.length; i++) {
                    const k = keys[i];
                    if (k === "itemType" || k === "creators" || k === "tags" || k === "notes" || k === "attachments" || k === "seeAlso" || k === "relations") continue;
                    const fieldId = Zotero.ItemFields.getID(k);
                    if (!fieldId) continue;
                    const mappedId = Zotero.ItemFields.getFieldIDFromTypeAndBase(typeId, fieldId);
                    if (mappedId && Number(mappedId) !== Number(fieldId)) {
                        const mappedName = Zotero.ItemFields.getName(mappedId);
                        if (mappedName) {
                            out[mappedName] = out[k];
                            delete out[k];
                        }
                    }
                }
            }
        }

        if (__state.mode === "web") {
            if (out.libraryCatalog === undefined && out.itemType !== "webpage" && __state.translatorLabel) {
                let valid = true;
                if (Zotero.ItemTypes && Zotero.ItemFields) {
                    const typeId = Zotero.ItemTypes.getID(out.itemType);
                    const fieldId = Zotero.ItemFields.getID("libraryCatalog");
                    if (typeId && fieldId && !Zotero.ItemFields.isValidForType(fieldId, typeId)) {
                        valid = false;
                    }
                }
                if (valid) out.libraryCatalog = __state.translatorLabel;
            }
        }
        return out;
    }

    function ZoteroItem(itemType) {
        this.itemType = itemType;
        this.creators = [];
        this.tags = [];
        this.notes = [];
        this.attachments = [];
        this.seeAlso = [];
    }
    ZoteroItem.prototype.complete = function() {
        const serialized = serializeCompletedItem(this);
        __state.items.push(serialized);
        if (typeof global.__zn_emit_item === "function") {
            try {
                global.__zn_emit_item(JSON.stringify(serialized));
            } catch (_) {}
        }
    };

    const ZU = {
        trim: function(s) { return s == null ? "" : String(s).trim(); },
        trimInternal: function(s) { return s == null ? "" : String(s).trim().replace(/\s+/g, " "); },
        superCleanString: function(s) {
            if (s == null) return "";
            return String(s).replace(/^[\s.,;:/\-()[\]{}'"]+/, "").replace(/[\s.,;:/\-()[\]{}'"]+$/, "").replace(/\s+/g, " ");
        },
        cleanString: function(s) { return ZU.trimInternal(s); },
        unescapeHTML: function(str, stripTags) {
            if (str == null) return "";
            let out = decodeEntities(String(str));
            if (stripTags) out = out.replace(/<[^>]+>/g, "");
            return out;
        },
        capitalizeTitle: function(str) {
            if (!str) return "";
            const words = String(str).split(/(\s+)/);
            let wordIdx = 0;
            const nonSpaceCount = words.filter(w => w.trim()).length;
            let afterColon = false;
            return words.map(token => {
                if (!token.trim()) return token;
                wordIdx++;
                const lower = token.toLowerCase();
                let res;
                if (wordIdx === 1 || wordIdx === nonSpaceCount || afterColon || !MINOR_WORDS.has(lower)) {
                    res = lower.charAt(0).toUpperCase() + lower.slice(1);
                } else {
                    res = lower;
                }
                afterColon = /[:?!.]$/.test(token);
                return res;
            }).join("");
        },
        cleanAuthor: function(author, type, useComma) {
            const role = type || "author";
            if (!author) return { lastName: "", creatorType: role };
            let name = ZU.trimInternal(String(author)).replace(/^by\s+/i, "");
            name = name.replace(/\s*\([^)]*\)\s*/g, " ").trim();
            if (!name) return { lastName: "", creatorType: role };

            let firstName = "";
            let lastName = "";
            if (useComma || name.includes(",")) {
                const parts = name.split(",");
                lastName = ZU.trimInternal(parts[0]);
                firstName = ZU.trimInternal(parts.slice(1).join(" "));
            } else {
                const parts = name.split(/\s+/);
                if (parts.length === 1) {
                    return { lastName: parts[0], creatorType: role, fieldMode: 1 };
                }
                // Check common surname particles like "van", "von", "de", "del", "la"
                let splitIdx = parts.length - 1;
                const particles = new Set(["van", "von", "de", "del", "della", "der", "di", "la", "le", "du", "st", "st."]);
                while (splitIdx > 1 && particles.has(parts[splitIdx - 1].toLowerCase())) {
                    splitIdx--;
                }
                firstName = parts.slice(0, splitIdx).join(" ");
                lastName = parts.slice(splitIdx).join(" ");
            }
            if (!firstName) {
                return { lastName: lastName, creatorType: role, fieldMode: 1 };
            }
            return { firstName: firstName, lastName: lastName, creatorType: role };
        },
        strToISO: function(str) {
            if (!str) return "";
            const s = ZU.trimInternal(String(str));
            // ISO YYYY-MM-DD or YYYY/MM/DD (optionally with T...)
            let m = /\b(\d{4})[-\/](\d{1,2})[-\/](\d{1,2})\b/.exec(s);
            if (m) return m[1] + "-" + pad2(m[2]) + "-" + pad2(m[3]);
            // Month DD, YYYY
            m = /\b([A-Za-z]{3,9})\.?\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(\d{4})\b/.exec(s);
            if (m && MONTHS[m[1].toLowerCase()]) return m[3] + "-" + MONTHS[m[1].toLowerCase()] + "-" + pad2(m[2]);
            // DD Month YYYY
            m = /\b(\d{1,2})(?:st|nd|rd|th)?\s+([A-Za-z]{3,9})\.?,?\s+(\d{4})\b/.exec(s);
            if (m && MONTHS[m[2].toLowerCase()]) return m[3] + "-" + MONTHS[m[2].toLowerCase()] + "-" + pad2(m[1]);
            // Month YYYY
            m = /\b([A-Za-z]{3,9})\.?,?\s+(\d{4})\b/.exec(s);
            if (m && MONTHS[m[1].toLowerCase()]) return m[2] + "-" + MONTHS[m[1].toLowerCase()];
            // YYYY-MM
            m = /\b(\d{4})[-\/](\d{1,2})\b/.exec(s);
            if (m) return m[1] + "-" + pad2(m[2]);
            // YYYY
            m = /\b(1\d{3}|20\d{2})\b/.exec(s);
            if (m) return m[1];
            return s;
        },
        cleanTags: function(tags) {
            if (!tags) return [];
            const arr = Array.isArray(tags) ? tags : String(tags).split(/[;,]/);
            const seen = new Set();
            const out = [];
            for (const t of arr) {
                const raw = typeof t === "string" ? t : (t && t.tag ? t.tag : "");
                const c = ZU.trimInternal(raw);
                if (c && !seen.has(c.toLowerCase())) {
                    seen.add(c.toLowerCase());
                    out.push(c);
                }
            }
            return out;
        },
        cleanDOI: function(doi) {
            if (!doi) return null;
            const m = /\b(10\.\d{4,9}\/[^\s&"'<>]+[^\s&"'<>.,;)])/.exec(String(doi));
            return m ? m[1] : null;
        },
        cleanISBN: function(isbn) {
            if (!isbn) return null;
            const digits = String(isbn).replace(/[^0-9Xx]/g, "");
            return (digits.length === 10 || digits.length === 13) ? digits : null;
        },
        cleanISSN: function(issn) {
            if (!issn) return null;
            const m = /\b(\d{4}-\d{3}[\dXx])\b/.exec(String(issn));
            return m ? m[1].toUpperCase() : null;
        },
        extractIdentifiers: function(str) {
            const text = String(str || "");
            const ids = [];
            const doiRe = /\b(10\.\d{4,9}\/[^\s&"'<>]+[^\s&"'<>.,;)])/g;
            let m;
            while ((m = doiRe.exec(text))) ids.push({ DOI: m[1] });
            const arxivRe = /\barXiv:(\d{4}\.\d{4,5}(?:v\d+)?|[a-z-]+\/\d{7}(?:v\d+)?)\b/gi;
            while ((m = arxivRe.exec(text))) ids.push({ arXiv: m[1] });
            const isbnRe = /\b(?:97[89][-\s]?)?\d{1,5}[-\s]?\d{1,7}[-\s]?\d{1,7}[-\s]?[\dXx]\b/g;
            while ((m = isbnRe.exec(text))) {
                const c = ZU.cleanISBN(m[0]);
                if (c) ids.push({ ISBN: c });
            }
            return ids;
        },
        xpath: function(doc, xpath, ns) {
            const owner = doc && doc.nodeType === 9 ? doc : (doc && doc.ownerDocument ? doc.ownerDocument : __state.doc);
            if (!owner) return [];
            const res = owner.evaluate(xpath, doc || owner, ns || null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
            const out = [];
            for (let i = 0; i < res.snapshotLength; i++) out.push(res.snapshotItem(i));
            return out;
        },
        xpathText: function(doc, xpath, ns, delimiter) {
            const nodes = ZU.xpath(doc, xpath, ns);
            if (!nodes.length) return null;
            const sep = delimiter === undefined ? ", " : delimiter;
            return nodes.map(n => n.textContent || "").join(sep);
        },
        getItemArray: function(doc, elem, urlRe, silentRe) {
            const root = elem || doc;
            const links = root.getElementsByTagName ? root.getElementsByTagName("a") : [];
            const items = {};
            for (let i = 0; i < links.length; i++) {
                const href = links[i].href;
                if (!href) continue;
                if (urlRe && !urlRe.test(href)) continue;
                if (silentRe && silentRe.test(href)) continue;
                const title = ZU.trimInternal(links[i].textContent);
                if (title) items[href] = title;
            }
            return items;
        },
        doGet: function(urls, done, onDone, _dontDelete, headers) {
            const list = Array.isArray(urls) ? urls : [urls];
            const hdrs = (headers && typeof headers === "object") ? headers : {};
            for (let i = 0; i < list.length; i++) {
                const target = resolveUrl(list[i], __state.url);
                const raw = JSON.parse(global.__zn_http_request(JSON.stringify({ method: "GET", url: target, headers: hdrs })));
                if (!raw.ok) {
                    __log("ZU.doGet blocked/failed (" + target + "): " + (raw.error || ("HTTP " + raw.status)));
                    continue;
                }
                if (typeof done === "function") {
                    done(raw.body || "", makeXhrLike(raw, target), raw.url || target);
                }
            }
            if (typeof onDone === "function") onDone();
        },
        doPost: function(url, body, done, headers) {
            const target = resolveUrl(url, __state.url);
            const hdrs = Object.assign({ "Content-Type": "application/x-www-form-urlencoded" }, (headers && typeof headers === "object") ? headers : {});
            const raw = JSON.parse(global.__zn_http_request(JSON.stringify({ method: "POST", url: target, body: String(body || ""), headers: hdrs })));
            if (!raw.ok) {
                __log("ZU.doPost blocked/failed (" + target + "): " + (raw.error || ("HTTP " + raw.status)));
                return;
            }
            if (typeof done === "function") {
                done(raw.body || "", makeXhrLike(raw, target), raw.url || target);
            }
        },
        processDocuments: function(urls, processor, onDone, onError) {
            const list = Array.isArray(urls) ? urls : [urls];
            for (let i = 0; i < list.length; i++) {
                const target = resolveUrl(list[i], __state.url);
                const raw = JSON.parse(global.__zn_http_request(JSON.stringify({ method: "GET", url: target })));
                if (!raw.ok) {
                    __log("ZU.processDocuments blocked/failed (" + target + "): " + (raw.error || ("HTTP " + raw.status)));
                    if (typeof onError === "function") onError(new Error(raw.error || "HTTP error"));
                    continue;
                }
                const doc = parseDocument(raw.body || "", raw.url || target, false, false);
                if (typeof processor === "function") processor(doc, raw.url || target);
            }
            if (typeof onDone === "function") onDone();
        },
        XRegExp: function(pattern, flags) {
            return new RegExp(pattern, flags || "");
        },
        parseContextObject: function(co, item) {
            if (!co) return false;
            const kev = typeof co === "string" ? co : String(co);
            const parsed = JSON.parse(global.__zn_parse_context_object(kev));
            if (!parsed || typeof parsed !== "object") return false;
            if (item && typeof item === "object") {
                for (const k of Object.keys(parsed)) {
                    if (k === "creators" && Array.isArray(parsed.creators)) {
                        if (!Array.isArray(item.creators)) item.creators = [];
                        for (const c of parsed.creators) item.creators.push(c);
                    } else if (k === "tags" || k === "attachments" || k === "notes" || k === "seeAlso") {
                        if (!Array.isArray(item[k])) item[k] = [];
                        for (const v of parsed[k]) item[k].push(v);
                    } else if (parsed[k] !== undefined && parsed[k] !== null && parsed[k] !== "") {
                        item[k] = parsed[k];
                    }
                }
            }
            return true;
        },
        resolveURL: function(url, base) {
            return resolveUrl(url, base || __state.url);
        },
        formatDate: function(dateObj, iso) {
            if (!dateObj || typeof dateObj !== "object") return "";
            const y = dateObj.year !== undefined ? String(dateObj.year) : "";
            const m = dateObj.month !== undefined ? pad2(Number(dateObj.month) + 1) : "";
            const d = dateObj.day !== undefined ? pad2(Number(dateObj.day)) : "";
            if (iso || true) {
                if (y && m && d) return y + "-" + m + "-" + d;
                if (y && m) return y + "-" + m;
                return y;
            }
            return y;
        },
        strToDate: function(str) {
            const iso = ZU.strToISO(str);
            const m = /^(\d{4})(?:-(\d{2})(?:-(\d{2}))?)?$/.exec(iso);
            if (!m) return {};
            const out = { year: parseInt(m[1], 10) };
            if (m[2]) out.month = parseInt(m[2], 10) - 1;
            if (m[3]) out.day = parseInt(m[3], 10);
            return out;
        },
        fieldIsValidForType: function(field, itemType) {
            if (field === "DOI") {
                return ["journalArticle", "conferencePaper", "preprint", "dataset", "book", "bookSection", "report"].indexOf(itemType) !== -1;
            }
            return true;
        },
    };
    ZU.httpGet = ZU.doGet;
    ZU.httpPost = ZU.doPost;

    function makeXhrLike(raw, target) {
        const hdrs = (raw && raw.headers && typeof raw.headers === "object") ? raw.headers : {};
        return {
            status: raw.status || 0,
            responseText: raw.body || "",
            response: raw.body || "",
            responseURL: raw.url || target,
            getResponseHeader: function(name) {
                if (!name) return null;
                const k = String(name).toLowerCase();
                return Object.prototype.hasOwnProperty.call(hdrs, k) ? hdrs[k] : null;
            },
            getAllResponseHeaders: function() {
                return Object.keys(hdrs).map(k => k + ": " + hdrs[k]).join("\r\n");
            },
        };
    }

    function hydrateZoteroItem(rawObj, ItemCtor) {
        const Ctor = (typeof ItemCtor === "function") ? ItemCtor : ZoteroItem;
        const item = new Ctor((rawObj && rawObj.itemType) || "webpage");
        if (rawObj && typeof rawObj === "object") {
            for (const k of Object.keys(rawObj)) {
                if (k === "complete") continue;
                item[k] = rawObj[k];
            }
            if (!Array.isArray(item.creators)) item.creators = [];
            if (!Array.isArray(item.tags)) item.tags = [];
            if (!Array.isArray(item.notes)) item.notes = [];
            if (!Array.isArray(item.attachments)) item.attachments = [];
            if (!Array.isArray(item.seeAlso)) item.seeAlso = [];
        }
        return item;
    }

    function ZoteroCollection() {
        this.type = "collection";
        this.name = "";
        this.children = [];
    }
    ZoteroCollection.prototype.complete = function() {
        // Collections collected cleanly; translators complete items independently.
    };

    // Built-in lightweight Embedded Metadata extractor (for sub-translator delegation)
    function extractEmbeddedItemJs(doc, url) {
        const metas = doc.querySelectorAll("meta");
        const map = Object.create(null);
        for (const m of metas) {
            const key = (m.getAttribute("name") || m.getAttribute("property") || "").trim().toLowerCase();
            const val = m.getAttribute("content") || m.getAttribute("contents") || "";
            if (!key || !val.trim()) continue;
            for (const part of key.split(/\s+/)) {
                if (!map[part]) map[part] = [];
                map[part].push(val.trim());
            }
        }
        const first = (keys) => {
            for (const k of keys) if (map[k] && map[k].length) return ZU.trimInternal(map[k][0]);
            return "";
        };
        let itemType = "webpage";
        if (first(["citation_journal_title"])) itemType = "journalArticle";
        else if (first(["citation_conference_title", "citation_conference"])) itemType = "conferencePaper";
        else if (first(["citation_book_title", "citation_inbook_title"])) itemType = "bookSection";
        else if (first(["citation_dissertation_institution"])) itemType = "thesis";
        else if (first(["citation_technical_report_institution"])) itemType = "report";
        else if (first(["citation_title", "citation_doi"])) itemType = "journalArticle";
        else if (first(["og:type"]).toLowerCase().includes("article")) itemType = "newspaperArticle";

        const item = new ZoteroItem(itemType);
        item.title = first(["citation_title", "dc.title", "dcterms.title", "og:title"]) || doc.title || "";
        const authors = map["citation_author"] || map["dc.creator"] || map["article:author"] || [];
        for (const a of authors) item.creators.push(ZU.cleanAuthor(a, "author"));
        const pub = first(["citation_journal_title", "dc.source", "og:site_name"]);
        if (pub) item.publicationTitle = pub;
        const date = first(["citation_publication_date", "citation_date", "dc.date", "article:published_time", "citation_year"]);
        if (date) item.date = ZU.strToISO(date);
        const doi = first(["citation_doi"]);
        if (doi) item.DOI = doi;
        const vol = first(["citation_volume"]);
        if (vol) item.volume = vol;
        const issue = first(["citation_issue"]);
        if (issue) item.issue = issue;
        const fp = first(["citation_firstpage"]);
        const lp = first(["citation_lastpage"]);
        if (fp) item.pages = lp ? (fp + "-" + lp) : fp;
        const issn = (map["citation_issn"] || []).join(", ");
        if (issn) item.ISSN = issn;
        const abs = first(["citation_abstract", "dc.description", "og:description", "description"]);
        if (abs) item.abstractNote = abs;
        item.url = first(["citation_public_url", "og:url"]) || url || doc.URL;
        const pdf = first(["citation_pdf_url"]);
        if (pdf) item.attachments.push({ title: "Full Text PDF", url: resolveUrl(pdf, item.url), mimeType: "application/pdf" });
        return item;
    }

    // Minimal RDF sub-translator stub (so real Embedded Metadata.js works cleanly!)
    function makeRdfSubTranslator(handlers, ItemCtor) {
        const Ctor = (typeof ItemCtor === "function") ? ItemCtor : ZoteroItem;
        const statements = [];
        return {
            itemType: null,
            defaultUnknownType: "webpage",
            Zotero: {
                RDF: {
                    addStatement: function(subj, pred, obj) {
                        statements.push([subj, pred, obj]);
                    },
                    getTargets: function(subj, pred) {
                        return statements.filter(s => s[0] === subj && s[1] === pred).map(s => s[2]);
                    },
                    getSources: function(pred, obj) {
                        return statements.filter(s => s[1] === pred && s[2] === obj).map(s => s[0]);
                    },
                    getArcsOut: function(subj) {
                        return statements.filter(s => s[0] === subj).map(s => s[1]);
                    },
                }
            },
            getNodes: function() {
                return statements.length ? [statements[0][0]] : [];
            },
            detectType: function() {
                for (const [, pred, val] of statements) {
                    const p = String(pred).toLowerCase();
                    const v = String(val).toLowerCase();
                    if (p.endsWith("type") && v.includes("article")) return "journalArticle";
                    if (p.endsWith("type") && v.includes("book")) return "book";
                }
                return this.defaultUnknownType || "webpage";
            },
            doImport: function() {
                const item = new Ctor(this.itemType || this.defaultUnknownType || "webpage");
                for (const [, pred, val] of statements) {
                    const p = String(pred).toLowerCase();
                    if (p.endsWith("/title") || p.endsWith("#title")) { if (!item.title) item.title = ZU.trimInternal(val); }
                    else if (p.endsWith("/creator") || p.endsWith("#creator")) item.creators.push(ZU.cleanAuthor(val, "author"));
                    else if (p.endsWith("/description") || p.endsWith("#description")) { if (!item.abstractNote) item.abstractNote = ZU.trimInternal(val); }
                    else if (p.endsWith("/date") || p.endsWith("#issued") || p.endsWith("/published_time")) { if (!item.date) item.date = ZU.strToISO(val); }
                    else if (p.endsWith("/publisher")) { if (!item.publisher) item.publisher = ZU.trimInternal(val); }
                    else if (p.endsWith("/language")) { if (!item.language) item.language = ZU.trimInternal(val); }
                    else if (p.endsWith("/url")) { if (!item.url) item.url = ZU.trimInternal(val); }
                    else if (p.endsWith("/site_name")) { if (!item.websiteTitle) item.websiteTitle = ZU.trimInternal(val); }
                }
                if (handlers.itemDone) handlers.itemDone(null, item);
                if (handlers.done) handlers.done(null, true);
            }
        };
    }

    const ZoteroHTTP = {
        request: function(method, url, options) {
            const opts = (options && typeof options === "object") ? options : {};
            const target = resolveUrl(url, __state.url);
            const raw = JSON.parse(global.__zn_http_request(JSON.stringify({
                method: String(method || "GET").toUpperCase(),
                url: target,
                body: opts.body !== undefined ? String(opts.body) : undefined,
                headers: (opts.headers && typeof opts.headers === "object") ? opts.headers : {},
            })));
            const xhr = makeXhrLike(raw, target);
            if (!raw.ok) {
                const err = new Error(raw.error || ("HTTP " + raw.status));
                err.status = raw.status || 0;
                err.xmlhttp = xhr;
                return Promise.reject(err);
            }
            return Promise.resolve(xhr);
        },
        doGet: function(url, onDone, _charset) {
            return ZoteroHTTP.request("GET", url).then(function(xhr) {
                if (typeof onDone === "function") onDone(xhr);
                return xhr;
            });
        },
        doPost: function(url, body, onDone, headers) {
            const hdrs = Object.assign({ "Content-Type": "application/x-www-form-urlencoded" }, headers || {});
            return ZoteroHTTP.request("POST", url, { body: body, headers: hdrs }).then(function(xhr) {
                if (typeof onDone === "function") onDone(xhr);
                return xhr;
            });
        },
        processDocuments: function(urls, processor, onDone, onError) {
            ZU.processDocuments(urls, processor, onDone, onError);
        },
    };

    const ZoteroDate = {
        strToDate: ZU.strToDate,
        strToISO: ZU.strToISO,
        formatDate: ZU.formatDate,
        dateToSQL: function(dateObj) {
            const iso = ZU.formatDate(dateObj, true);
            if (!iso) return "0000-00-00";
            const parts = iso.split("-");
            return (parts[0] || "0000") + "-" + (parts[1] || "00") + "-" + (parts[2] || "00");
        },
    };

    let __baseRdfAjaw = null;
    function __ensureRdfEngine() {
        if (!Zotero.__rdfVendorLoaded && typeof global.__zn_ensure_rdf === "function") {
            global.__zn_ensure_rdf();
            if (Zotero.RDF && Zotero.RDF.AJAW) {
                __baseRdfAjaw = Zotero.RDF.AJAW;
            }
            if (__baseGlobals && Object.prototype.hasOwnProperty.call(global, "$rdf")) {
                __baseGlobals.add("$rdf");
            }
        } else if (Zotero.RDF && Zotero.RDF.AJAW && !__baseRdfAjaw) {
            __baseRdfAjaw = Zotero.RDF.AJAW;
        }
    }

    // Clean-room in-memory RDF triple-store implementing the Zotero.RDF API so RDF-based
    // translators (including Embedded Metadata -> RDF.js) work natively without vendored AGPL RDF code.
    function createCleanRoomRdfStore() {
        const RDF_NS = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
        const statements = [];
        const seen = new Set();
        const namespaces = Object.create(null);
        const containerCounts = Object.create(null);
        let blankSeq = 0;

        function RdfSym(uri) {
            this.termType = "symbol";
            this.uri = String(uri);
        }
        RdfSym.prototype.toNT = function() { return "<" + this.uri + ">"; };
        RdfSym.prototype.toString = function() { return this.uri; };

        function RdfBlank(id) {
            this.termType = "bnode";
            this.id = id;
        }
        RdfBlank.prototype.toNT = function() { return "_:b" + this.id; };
        RdfBlank.prototype.toString = function() { return "_:b" + this.id; };

        function toRes(v) {
            if (v && typeof v === "object" && (v.termType === "symbol" || v.termType === "bnode")) {
                return v;
            }
            return new RdfSym(String(v));
        }

        function resKey(v) {
            if (v && typeof v === "object") {
                if (v.termType === "bnode") return "_:b" + v.id;
                if (typeof v.uri === "string") return "<" + v.uri + ">";
                if (typeof v.toNT === "function") return v.toNT();
            }
            return "<" + String(v) + ">";
        }

        function cleanLit(v) {
            return String(v).replace(/[\x00-\x08\x0B\x0C\x0E-\x1F]/g, "");
        }

        const store = {
            addNamespace: function(prefix, uri) {
                namespaces[String(prefix)] = String(uri);
            },
            newResource: function() {
                blankSeq += 1;
                return new RdfBlank(blankSeq);
            },
            addStatement: function(about, relation, value, literal) {
                if (about === null || about === undefined) {
                    throw new Error("about must be defined in Zotero.RDF.addStatement");
                }
                if (relation === null || relation === undefined) {
                    throw new Error("relation must be defined in Zotero.RDF.addStatement");
                }
                if (value === null || value === undefined) {
                    throw new Error("value must be defined in Zotero.RDF.addStatement");
                }
                const s = toRes(about);
                const p = toRes(relation);
                const isLit = Boolean(literal);
                const o = isLit ? cleanLit(value) : toRes(value);
                const key = resKey(s) + "\0" + p.uri + "\0" + (isLit ? ("L:" + o) : ("R:" + resKey(o)));
                if (seen.has(key)) return;
                seen.add(key);
                statements.push({ s: s, p: p, o: o, lit: isLit });
            },
            newContainer: function(type, about) {
                const map = { bag: "Bag", seq: "Seq", alt: "Alt" };
                const kind = map[String(type).toLowerCase()];
                if (!kind) throw new Error("Invalid container type in Zotero.RDF.newContainer");
                const res = toRes(about);
                store.addStatement(res, RDF_NS + "type", RDF_NS + kind, false);
                containerCounts[resKey(res)] = 1;
                return res;
            },
            addContainerElement: function(about, element, literal) {
                const res = toRes(about);
                const k = resKey(res);
                if (!containerCounts[k]) containerCounts[k] = 1;
                const idx = containerCounts[k]++;
                store.addStatement(res, RDF_NS + "_" + idx, element, Boolean(literal));
            },
            getContainerElements: function(about) {
                const liPrefix = RDF_NS + "_";
                const sk = resKey(toRes(about));
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    if (resKey(st.s) !== sk) continue;
                    const uri = st.p.uri || "";
                    if (uri.startsWith(liPrefix)) {
                        const tail = uri.slice(liPrefix.length);
                        const num = parseInt(tail, 10);
                        if (String(num) === tail && num >= 1) {
                            out[num - 1] = st.o;
                        }
                    }
                }
                return out;
            },
            getAllResources: function() {
                const out = [];
                const seenSubj = new Set();
                for (let i = 0; i < statements.length; i++) {
                    const k = resKey(statements[i].s);
                    if (!seenSubj.has(k)) {
                        seenSubj.add(k);
                        out.push(statements[i].s);
                    }
                }
                return out;
            },
            getResourceURI: function(resource) {
                if (typeof resource === "string") return resource;
                if (resource && typeof resource.uri === "string") return resource.uri;
                const vals = store.getStatementsMatching(resource, RDF_NS + "value");
                if (vals && vals.length) return vals[0][2];
                if (resource && typeof resource.toNT === "function") return resource.toNT();
                throw new Error("Zotero.RDF: getResourceURI called on invalid resource");
            },
            getArcsIn: function(resource) {
                const ok = resKey(toRes(resource));
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    if (!st.lit && resKey(st.o) === ok) out.push(st.p.uri);
                }
                return out.length ? out : false;
            },
            getArcsOut: function(resource) {
                const sk = resKey(toRes(resource));
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    if (resKey(statements[i].s) === sk) out.push(statements[i].p.uri);
                }
                return out.length ? out : false;
            },
            getSources: function(resource, property) {
                const pk = toRes(property).uri;
                const ok = resKey(toRes(resource));
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    if (st.p.uri === pk && !st.lit && resKey(st.o) === ok) {
                        out.push(st.s);
                    }
                }
                return out.length ? out : false;
            },
            getTargets: function(resource, property) {
                const sk = resKey(toRes(resource));
                const pk = toRes(property).uri;
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    if (resKey(st.s) === sk && st.p.uri === pk) {
                        out.push(st.o);
                    }
                }
                return out.length ? out : false;
            },
            getStatementsMatching: function(subj, pred, obj, objLiteral, justOne) {
                const sk = (subj !== null && subj !== undefined) ? resKey(toRes(subj)) : null;
                const pk = (pred !== null && pred !== undefined) ? toRes(pred).uri : null;
                const hasObj = (obj !== null && obj !== undefined);
                const objLitStr = hasObj && objLiteral ? cleanLit(obj) : null;
                const objKey = hasObj && !objLiteral ? resKey(toRes(obj)) : null;
                const out = [];
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    if (sk !== null && resKey(st.s) !== sk) continue;
                    if (pk !== null && st.p.uri !== pk) continue;
                    if (hasObj) {
                        if (objLiteral) {
                            if (!st.lit || st.o !== objLitStr) continue;
                        } else if (st.lit || resKey(st.o) !== objKey) {
                            continue;
                        }
                    }
                    out.push([st.s, st.p, st.o]);
                    if (justOne) break;
                }
                return out.length ? out : false;
            },
            serialize: function(dataMode) {
                if (dataMode === "rdf/n3") {
                    return statements.map(st => {
                        const o = st.lit ? JSON.stringify(st.o) : st.o.toNT();
                        return st.s.toNT() + " " + st.p.toNT() + " " + o + " .";
                    }).join("\n");
                }
                const esc = s => String(s)
                    .replace(/&/g, "&amp;")
                    .replace(/</g, "&lt;")
                    .replace(/>/g, "&gt;")
                    .replace(/"/g, "&quot;");
                let xml = '<rdf:RDF xmlns:rdf="' + RDF_NS + '">\n';
                for (let i = 0; i < statements.length; i++) {
                    const st = statements[i];
                    const aboutAttr = st.s.termType === "bnode"
                        ? ' rdf:nodeID="b' + st.s.id + '"'
                        : ' rdf:about="' + esc(st.s.uri) + '"';
                    xml += '  <rdf:Description' + aboutAttr + '>';
                    if (st.lit) {
                        xml += '<rdf:value>' + esc(st.o) + '</rdf:value>';
                    }
                    xml += '</rdf:Description>\n';
                }
                xml += '</rdf:RDF>\n';
                return xml;
            },
        };
        return store;
    }

    function __initRdfStore(parseInput) {
        __ensureRdfEngine();
        const $rdf = __baseRdfAjaw || (Zotero.RDF && Zotero.RDF.AJAW);
        if (!$rdf || !Zotero.Translate || !Zotero.Translate.IO || !Zotero.Translate.IO._RDFSandbox) {
            Zotero.RDF = createCleanRoomRdfStore();
            return;
        }
        const ds = new $rdf.IndexedFormula();
        const sandbox = new Zotero.Translate.IO._RDFSandbox(ds);
        sandbox.AJAW = $rdf;
        Zotero.RDF = sandbox;
        if (parseInput && __state.ioBuffer && __state.ioBuffer.length > 0) {
            if (__state.dataMode === "rdf/n3") {
                const n3 = new $rdf.N3Parser(ds, ds, "", "", null, null, "", null);
                n3.loadBuf(__state.ioBuffer);
            } else {
                const xml = Zotero.getXML();
                const parser = new $rdf.RDFParser(ds);
                parser.parse(xml, "");
            }
        }
    }

    const Zotero = {
        Item: ZoteroItem,
        Collection: ZoteroCollection,
        Utilities: ZU,
        HTTP: ZoteroHTTP,
        Date: ZoteroDate,
        debug: function(msg) { __log(msg); },
        logError: function(err) { __log(err && err.message ? err.message : String(err)); },
        done: function(val) {
            __state.doneCalled = true;
            if (val !== undefined && val !== null && val !== false && __state.detectedType === null) {
                __state.detectedType = String(val);
            }
            if (typeof global.__zn_done === "function") {
                try {
                    global.__zn_done(val === undefined || val === null || val === false ? "" : String(val));
                } catch (_) {}
            }
        },
        monitorDOMChanges: function() {},
        setCharacterSet: function(_cs) {},
        setProgress: function(_p) {},
        // Import I/O (`detectImport` / `doImport`)
        getXML: function() {
            const raw = String(__state.ioBuffer || "");
            const trimmed = raw.trim();
            if (!trimmed || trimmed[0] !== "<") {
                throw new Error("Invalid XML input");
            }
            const xmlDoc = parseDocument(raw, "", true, false);
            if (!xmlDoc.documentElement) {
                throw new Error("XML document has no root element");
            }
            return xmlDoc;
        },
        read: function(amount) {
            if ((__state.dataMode === "rdf" || __state.dataMode === "rdf/xml" || __state.dataMode === "rdf/n3") && __state.ioBuffer === "" && Zotero.RDF && typeof Zotero.RDF.serialize === "function") {
                __state.ioBuffer = Zotero.RDF.serialize(__state.dataMode);
            }
            const buf = __state.ioBuffer;
            if (__state.ioPos >= buf.length) return false;
            if (amount === undefined || amount === null) {
                // Line-oriented read when no byte/char count is given (matching Zotero's `Zotero.read()`).
                let nl = buf.indexOf("\n", __state.ioPos);
                if (nl === -1) {
                    const rest = buf.slice(__state.ioPos);
                    __state.ioPos = buf.length;
                    return rest.replace(/\r$/, "");
                }
                const line = buf.slice(__state.ioPos, nl).replace(/\r$/, "");
                __state.ioPos = nl + 1;
                return line;
            }
            const n = Math.max(1, Number(amount) || 4096);
            const chunk = buf.slice(__state.ioPos, __state.ioPos + n);
            __state.ioPos += chunk.length;
            return chunk;
        },
        // Export I/O (`doExport`)
        nextItem: function() {
            if (!__state.exportItems || __state.exportItems.length === 0) return false;
            let next = __state.exportItems.shift();
            if (next && typeof next === "object") {
                if (!next.uri && next.key) {
                    next.uri = next.key;
                    delete next.key;
                }
                if (__state.legacyExport) {
                    if (next.dateAdded && Zotero.Date && Zotero.Date.isoToSQL) next.dateAdded = Zotero.Date.isoToSQL(next.dateAdded);
                    if (next.dateModified && Zotero.Date && Zotero.Date.isoToSQL) next.dateModified = Zotero.Date.isoToSQL(next.dateModified);
                    if (next.accessDate && Zotero.Date && Zotero.Date.isoToSQL) next.accessDate = Zotero.Date.isoToSQL(next.accessDate);
                    if (Zotero.Utilities && Zotero.Utilities.Item && Zotero.Utilities.Item.itemToLegacyExportFormat) {
                        next = Zotero.Utilities.Item.itemToLegacyExportFormat(next);
                    }
                }
                if (!Array.isArray(next.creators)) next.creators = [];
                if (!Array.isArray(next.tags)) next.tags = [];
                if (!Array.isArray(next.notes)) next.notes = [];
                if (!Array.isArray(next.attachments)) next.attachments = [];
                if (!Array.isArray(next.seeAlso)) next.seeAlso = [];
                for (let i = 0; i < next.creators.length; i++) {
                    const c = next.creators[i];
                    if (c && c.name) {
                        c.lastName = c.name;
                        c.firstName = "";
                        delete c.name;
                        c.fieldMode = 1;
                    }
                }
                next.itemID = ++__state.nextItemId;
            }
            return next;
        },
        nextCollection: function() {
            if (!__state.exportCollections || __state.exportCollections.length === 0) return false;
            return __state.exportCollections.shift();
        },
        write: function(str) {
            if (str !== undefined && str !== null) {
                const chunk = String(str);
                __state.exportOutput += chunk;
                if (typeof global.__zn_write_export === "function") {
                    try {
                        global.__zn_write_export(chunk);
                    } catch (_) {}
                }
            }
        },
        getOption: function(opt) {
            if (__state.displayOptions && Object.prototype.hasOwnProperty.call(__state.displayOptions, opt)) {
                return __state.displayOptions[opt];
            }
            return undefined;
        },
        getHiddenOption: function(opt) {
            return Zotero.getOption(opt);
        },
        // Two-phase multi-item selection (`{choices}` on phase 1, filtered subset on phase 2)
        selectItems: function(items, callback) {
            const rawItems = items || {};
            const isArr = Array.isArray(rawItems);
            const entries = isArr
                ? rawItems.map((it, idx) => [String(idx), (it && typeof it === "object") ? (it.title || String(idx)) : String(it)])
                : Object.keys(rawItems).map(k => [String(k), String(rawItems[k])]);

            // Phase 1: multiple items and caller hasn't selected keys yet -> record choices and pause.
            if (__state.selectedKeys === null && entries.length > 1) {
                __state.choices = entries.map(([key, title]) => ({ key: key, title: title }));
                if (typeof global.__zn_emit_choice === "function") {
                    for (let ci = 0; ci < __state.choices.length; ci++) {
                        try {
                            global.__zn_emit_choice(__state.choices[ci].key, __state.choices[ci].title);
                        } catch (_) {}
                    }
                }
                const empty = isArr ? [] : {};
                if (typeof callback === "function") {
                    callback(empty);
                    return;
                }
                return Promise.resolve(empty);
            }

            // Phase 2 (or single-item choice): filter to requested keys.
            let chosen;
            if (__state.selectedKeys !== null) {
                const allow = new Set(__state.selectedKeys.map(String));
                if (isArr) {
                    chosen = rawItems.filter((_, idx) => allow.has(String(idx)));
                } else {
                    chosen = {};
                    for (const k of Object.keys(rawItems)) {
                        if (allow.has(String(k))) chosen[k] = rawItems[k];
                    }
                }
            } else {
                chosen = rawItems;
            }
            if (typeof callback === "function") {
                callback(chosen);
                return;
            }
            return Promise.resolve(chosen);
        },
        loadTranslator: function(type) {
            const parentItemCtor = (this && typeof this.Item === "function") ? this.Item : ZoteroItem;
            const kind = String(type || "import").toLowerCase();
            let targetIds = [];
            let docRef = __state.doc;
            let stringRef = "";
            let searchRef = null;
            const handlers = {};
            const loader = {
                type: kind,
                setTranslator: function(id) {
                    const list = Array.isArray(id) ? id : [id];
                    targetIds = [];
                    for (let i = 0; i < list.length; i++) {
                        const entry = list[i];
                        if (entry && typeof entry === "object" && entry.translatorID) {
                            targetIds.push(String(entry.translatorID));
                        } else if (entry) {
                            targetIds.push(String(entry));
                        }
                    }
                },
                setDocument: function(d) { docRef = d; },
                setString: function(s) { stringRef = String(s == null ? "" : s); },
                setSearch: function(s) { searchRef = s; },
                setHandler: function(ev, fn) { handlers[ev] = fn; },
                getTranslators: function() {
                    const list = targetIds.map(id => ({ translatorID: id }));
                    if (typeof handlers.translators === "function") {
                        handlers.translators(loader, list);
                    }
                    return Promise.resolve(list);
                },
                getTranslatorObject: function(cb) {
                    const targetId = targetIds[0] || "";
                    let srcMeta = null;
                    try {
                        if (typeof global.__zn_read_translator_source === "function" && targetId) {
                            const parsed = JSON.parse(global.__zn_read_translator_source(targetId));
                            if (parsed && parsed.ok && parsed.code) srcMeta = parsed;
                        }
                    } catch (_) {}

                    if (srcMeta) {
                        let subPos = 0;
                        const childZ = Object.create(Zotero);
                        function ChildItem(itemType) {
                            this.itemType = itemType;
                            this.creators = [];
                            this.tags = [];
                            this.notes = [];
                            this.attachments = [];
                            this.seeAlso = [];
                        }
                        ChildItem.prototype.complete = function() {
                            const parentItem = hydrateZoteroItem(serializeCompletedItem(this), parentItemCtor);
                            if (typeof handlers.itemDone === "function") {
                                handlers.itemDone(loader, parentItem);
                            } else {
                                parentItem.complete();
                            }
                        };
                        childZ.Item = ChildItem;
                        childZ.read = function(amount) {
                            const buf = stringRef;
                            if (subPos >= buf.length) return false;
                            if (amount === undefined || amount === null) {
                                const nl = buf.indexOf("\n", subPos);
                                if (nl === -1) {
                                    const rest = buf.slice(subPos);
                                    subPos = buf.length;
                                    return rest.replace(/\r$/, "");
                                }
                                const line = buf.slice(subPos, nl).replace(/\r$/, "");
                                subPos = nl + 1;
                                return line;
                            }
                            const n = Math.max(1, Number(amount) || 4096);
                            const chunk = buf.slice(subPos, subPos + n);
                            subPos += chunk.length;
                            return chunk;
                        };
                        childZ.getXML = function() {
                            const raw = String(stringRef || "");
                            const trimmed = raw.trim();
                            if (!trimmed || trimmed[0] !== "<") throw new Error("Invalid XML input");
                            const xmlDoc = parseDocument(raw, "", true, false);
                            if (!xmlDoc.documentElement) throw new Error("XML document has no root element");
                            return xmlDoc;
                        };
                        if (srcMeta.dataMode === "rdf" || srcMeta.dataMode === "rdf/xml" || srcMeta.dataMode === "rdf/n3" || targetId === "5e3ad958-ac79-463d-812b-a86a9235c28f") {
                            __ensureRdfEngine();
                            const $rdf = __baseRdfAjaw || (Zotero.RDF && Zotero.RDF.AJAW);
                            if ($rdf && Zotero.Translate && Zotero.Translate.IO && Zotero.Translate.IO._RDFSandbox) {
                                const ds = new $rdf.IndexedFormula();
                                const rdfBox = new Zotero.Translate.IO._RDFSandbox(ds);
                                rdfBox.AJAW = $rdf;
                                childZ.RDF = rdfBox;
                                if (stringRef && stringRef.length > 0) {
                                    try {
                                        if (srcMeta.dataMode === "rdf/n3") {
                                            new $rdf.N3Parser(ds, ds, "", "", null, null, "", null).loadBuf(stringRef);
                                        } else {
                                            new $rdf.RDFParser(ds).parse(childZ.getXML(), "");
                                        }
                                    } catch (_) {}
                                }
                            } else {
                                childZ.RDF = createCleanRoomRdfStore();
                            }
                        }

                        // Collect top-level function and var/let/const identifiers to expose as live properties
                        const declNames = [];
                        const seenDecl = Object.create(null);
                        const declRe = /^(?:async\s+)?function\s+([A-Za-z_$][\w$]*)|^(?:var|let|const)\s+([A-Za-z_$][\w$]*)/gm;
                        let dm;
                        while ((dm = declRe.exec(srcMeta.code)) !== null) {
                            const nm = dm[1] || dm[2];
                            if (nm && !seenDecl[nm] && nm !== "testCases" && nm !== "Zotero" && nm !== "Z" && nm !== "ZU") {
                                seenDecl[nm] = true;
                                declNames.push(nm);
                            }
                        }
                        let exportTail = "\nvar __out = { Zotero: Zotero, Z: Z, ZU: ZU };\n";
                        for (let i = 0; i < declNames.length; i++) {
                            const nm = declNames[i];
                            exportTail += "try { Object.defineProperty(__out, " + JSON.stringify(nm) + ", { enumerable: true, configurable: true, get: function(){ return " + nm + "; }, set: function(v){ try { " + nm + " = v; } catch(_){} } }); } catch(_){}\n";
                        }
                        exportTail += "if (typeof exports === 'object' && exports) {\n"
                            + "  for (var __ek in exports) { if (!(__ek in __out)) { (function(k){ Object.defineProperty(__out, k, { enumerable: true, configurable: true, get: function(){ return exports[k]; }, set: function(v){ exports[k] = v; } }); })(__ek); } }\n"
                            + "  return new Proxy(__out, { get: function(t, p) { return (p in t) ? t[p] : exports[p]; }, set: function(t, p, v) { if (p in t) { t[p] = v; } exports[p] = v; return true; } });\n"
                            + "}\n";
                        exportTail += "return __out;\n";

                        try {
                            const factory = new Function(
                                "Zotero", "Z", "ZU", "ZT", "ZW", "attr", "text", "requestText", "requestJSON", "requestDocument",
                                srcMeta.code + exportTail
                            );
                            const childObj = factory(childZ, childZ, Zotero.Utilities, ZT, ZW, attr, text, requestText, requestJSON, requestDocument);
                            if (typeof cb === "function") cb(childObj);
                            return Promise.resolve(childObj);
                        } catch (err) {
                            __log("getTranslatorObject(" + targetId + ") eval failed: " + (err && err.message ? err.message : String(err)));
                        }
                    }

                    if (targetId === "5e3ad958-ac79-463d-812b-a86a9235c28f") {
                        const rdf = makeRdfSubTranslator(handlers, parentItemCtor);
                        if (typeof cb === "function") cb(rdf);
                        return Promise.resolve(rdf);
                    }
                    const proxy = {
                        doWeb: function(d, u) {
                            if (d) docRef = d;
                            return loader.translate(u);
                        },
                        doImport: function() { return loader.translate(); },
                        doSearch: function(s) {
                            if (s) searchRef = s;
                            return loader.translate();
                        },
                        getNodes: function() { return []; },
                    };
                    if (typeof cb === "function") cb(proxy);
                    return Promise.resolve(proxy);
                },
                translate: function(overrideUrl) {
                    const subDoc = docRef || __state.doc;
                    const subUrl = overrideUrl || (subDoc && subDoc.URL) || __state.url || "";
                    const subHtml = (kind === "web")
                        ? (subDoc === __state.doc ? __state.html : (subDoc ? serializeNode(subDoc) : ""))
                        : "";
                    const candidates = targetIds.length ? targetIds : [""];
                    let lastRes = null;
                    let hydrated = [];
                    for (let ci = 0; ci < candidates.length; ci++) {
                        const tid = candidates[ci];
                        const reqPayload = {
                            kind: kind,
                            translator_id: tid,
                            text: stringRef,
                            url: subUrl,
                            html: subHtml,
                            search: searchRef,
                        };
                        let res;
                        try {
                            res = JSON.parse(global.__zn_sub_translate(JSON.stringify(reqPayload)));
                        } catch (err) {
                            res = { ok: false, items: [], error: String(err) };
                        }
                        lastRes = res;
                        if (res && Array.isArray(res.items) && res.items.length > 0) {
                            hydrated = res.items.map(raw => hydrateZoteroItem(raw, parentItemCtor));
                            break;
                        }
                        if (kind === "web" && tid === "951c027d-74ac-47d4-a107-9c3069ab7b48" && subDoc) {
                            hydrated = [hydrateZoteroItem(serializeCompletedItem(extractEmbeddedItemJs(subDoc, subUrl)), parentItemCtor)];
                            break;
                        }
                    }

                    if (hydrated.length > 0) {
                        for (const item of hydrated) {
                            if (typeof handlers.itemDone === "function") {
                                handlers.itemDone(loader, item);
                            } else {
                                item.complete();
                            }
                        }
                        if (typeof handlers.done === "function") handlers.done(loader, true);
                        return Promise.resolve(hydrated);
                    }
                    if (lastRes && lastRes.error) __log("loadTranslator(" + kind + ":" + candidates.join(",") + "): " + lastRes.error);
                    if (typeof handlers.done === "function") handlers.done(loader, false);
                    return Promise.resolve([]);
                }
            };
            return loader;
        },
        getHiddenBrowser: function() { return null; },
        getHiddenPref: function(_pref) { return undefined; },
    };

    function attr(doc, selector, attrName, index) {
        if (!doc || !selector) return "";
        const nodes = doc.querySelectorAll ? doc.querySelectorAll(selector) : [];
        const el = nodes[index || 0];
        if (!el) return "";
        if (attrName === "href") return el.href || "";
        if (attrName === "src") return el.src || "";
        const v = el.getAttribute ? el.getAttribute(attrName) : null;
        return v === null || v === undefined ? "" : v;
    }

    function text(doc, selector, index) {
        if (!doc || !selector) return "";
        const nodes = doc.querySelectorAll ? doc.querySelectorAll(selector) : [];
        const el = nodes[index || 0];
        if (!el) return "";
        return Zotero.Utilities.trimInternal(el.textContent || "");
    }

    function requestRaw(url, options) {
        const opts = (options && typeof options === "object") ? options : {};
        const target = resolveUrl(url, __state.url);
        const method = String(opts.method || "GET").toUpperCase();
        const hdrs = (opts.headers && typeof opts.headers === "object") ? opts.headers : {};
        const raw = JSON.parse(global.__zn_http_request(JSON.stringify({
            method: method,
            url: target,
            body: opts.body !== undefined ? String(opts.body) : undefined,
            headers: hdrs,
        })));
        if (!raw.ok) {
            const err = new Error(raw.error || ("HTTP " + raw.status));
            err.status = raw.status || 0;
            return Promise.reject(err);
        }
        return Promise.resolve({
            status: raw.status || 200,
            responseURL: raw.url || target,
            headers: raw.headers || {},
            body: raw.body || "",
        });
    }

    function requestText(url, options) {
        return requestRaw(url, options).then(r => r.body);
    }

    function requestJSON(url, options) {
        return requestText(url, options).then(t => JSON.parse(t));
    }

    function requestDocument(url, options) {
        const target = resolveUrl(url, __state.url);
        return requestRaw(target, options).then(r => parseDocument(r.body, r.responseURL || target, false, false));
    }

    const ZT = {
        attr: attr,
        text: text,
        getDocument: requestDocument,
        request: requestRaw,
        requestText: requestText,
        requestJSON: requestJSON,
        requestDocument: requestDocument,
    };
    const ZW = {
        attr: attr,
        text: text,
        cleanAuthor: ZU.cleanAuthor,
        strToISO: ZU.strToISO,
        trimInternal: ZU.trimInternal,
    };
    ZU.HTTP = ZoteroHTTP;
    ZU.request = requestRaw;
    ZU.requestText = requestText;
    ZU.requestJSON = requestJSON;
    ZU.requestDocument = requestDocument;
    ZU.Translate = ZT;
    ZU.Web = ZW;

    global.Zotero = Zotero;
    global.Z = Zotero;
    global.ZU = ZU;
    global.ZT = ZT;
    global.ZW = ZW;
    global.attr = attr;
    global.text = text;
    global.requestText = requestText;
    global.requestJSON = requestJSON;
    global.requestDocument = requestDocument;
    global.document = blankHtmlDocument();

    let __baseGlobals = null;
    let __runEntry = null;

    global.__znSnapshotGlobals = function() {
        __baseGlobals = new Set(Object.getOwnPropertyNames(global));
        if (Zotero.RDF && Zotero.RDF.AJAW && !__baseRdfAjaw) {
            __baseRdfAjaw = Zotero.RDF.AJAW;
        }
    };

    // Bytecode of a translator (see `scoped_translator_script`) hands its entry points here.
    global.__znSetRunEntry = function(entry) {
        __runEntry = entry;
    };

    global.__znLoadTranslatorCode = function(code) {
        __runEntry = null;
        // Zero formal parameters so top-level `let`/`const` (e.g. `let text = ...`)
        // never collide with parameter names while staying 100% isolated from globalThis.
        const wrapper = new Function(
            String(code || "") + "\n" +
            "return {\n" +
            "  detectWeb: typeof detectWeb === 'function' ? detectWeb : null,\n" +
            "  doWeb: typeof doWeb === 'function' ? doWeb : null,\n" +
            "  detectImport: typeof detectImport === 'function' ? detectImport : null,\n" +
            "  doImport: typeof doImport === 'function' ? doImport : null,\n" +
            "  doExport: typeof doExport === 'function' ? doExport : null,\n" +
            "  detectSearch: typeof detectSearch === 'function' ? detectSearch : null,\n" +
            "  doSearch: typeof doSearch === 'function' ? doSearch : null\n" +
            "};\n"
        );
        __runEntry = wrapper();
    };

    global.__znCleanupAfterRun = function() {
        __runEntry = null;
        __state.doc = null;
        __state.html = "";
        __state.url = "";
        __state.ioBuffer = "";
        __state.ioPos = 0;
        __state.exportItems = [];
        __state.exportCollections = [];
        __state.exportOutput = "";
        __state.items = [];
        __state.choices = [];
        __state.selectedKeys = null;
        __state.displayOptions = {};
        __state.searchItem = null;
        __state.logs = [];
        __state.error = null;
        __state.rdfInitError = null;
        __state.detectedType = null;
        __state.doneCalled = false;
        global.document = null;
        if (__baseRdfAjaw) {
            Zotero.RDF = { AJAW: __baseRdfAjaw };
        } else {
            delete Zotero.RDF;
        }
        if (__baseGlobals) {
            const names = Object.getOwnPropertyNames(global);
            for (let i = 0; i < names.length; i++) {
                const k = names[i];
                if (!__baseGlobals.has(k)) {
                    try { delete global[k]; } catch (_) {}
                }
            }
        }
    };

    function __resetSession(id, label, displayOptsJson, mode, minVersion, dataMode) {
        __runEntry = null;
        __state.mode = mode || "web";
        __state.translatorId = id || "";
        __state.translatorLabel = label || "";
        __state.minVersion = minVersion || "";
        __state.dataMode = dataMode || "";
        __state.legacyExport = !!(minVersion && Zotero.Utilities && Zotero.Utilities.semverCompare && Zotero.Utilities.semverCompare("4.0.27", minVersion) > 0);
        __state.nextItemId = 0;
        __state.url = "";
        __state.html = "";
        __state.doc = null;
        __state.detectedType = null;
        __state.items = [];
        __state.choices = [];
        __state.selectedKeys = null;
        __state.ioBuffer = "";
        __state.ioPos = 0;
        __state.exportItems = [];
        __state.exportCollections = [];
        __state.exportOutput = "";
        __state.displayOptions = displayOptsJson ? JSON.parse(displayOptsJson) : {};
        __state.searchItem = null;
        __state.logs = [];
        __state.error = null;
        __state.rdfInitError = null;
        __state.doneCalled = false;
        global.document = blankHtmlDocument();
    }

    // ---------------- Host Entrypoints ----------------
    global.__znInitSession = function(id, label, url, html, selectedKeysJson, displayOptsJson) {
        __resetSession(id, label, displayOptsJson, "web", "", "");
        __state.url = url;
        __state.html = html;
        // The page is parsed when a translator first reads the tree (see `lazyHtmlDocument`).
        __state.doc = lazyHtmlDocument(html, url);
        __state.selectedKeys = (selectedKeysJson && selectedKeysJson !== "null") ? JSON.parse(selectedKeysJson) : null;
        global.document = __state.doc;
    };

    global.__znInitImportSession = function(id, label, textInput, displayOptsJson, minVersion, dataMode) {
        __resetSession(id, label, displayOptsJson, "import", minVersion, dataMode);
        __state.ioBuffer = String(textInput == null ? "" : textInput);
        __state.ioPos = 0;
        if (dataMode === "rdf" || dataMode === "rdf/xml" || dataMode === "rdf/n3") {
            try {
                __initRdfStore(true);
            } catch (err) {
                __state.rdfInitError = (err && err.message) ? err.message : String(err);
            }
        }
    };

    global.__znInitExportSession = function(id, label, itemsJson, displayOptsJson, minVersion, dataMode) {
        __resetSession(id, label, displayOptsJson, "export", minVersion, dataMode);
        __state.exportItems = itemsJson ? JSON.parse(itemsJson) : [];
        __state.exportCollections = [];
        __state.exportOutput = "";
        if (dataMode === "rdf" || dataMode === "rdf/xml" || dataMode === "rdf/n3") {
            __initRdfStore(false);
        }
    };

    global.__znInitSearchSession = function(id, label, searchJson, displayOptsJson) {
        __resetSession(id, label, displayOptsJson, "search", "", "");
        __state.searchItem = searchJson ? JSON.parse(searchJson) : {};
    };

    function __getEntry(name) {
        if (__runEntry && typeof __runEntry[name] === "function") return __runEntry[name];
        if (typeof global[name] === "function") return global[name];
        return null;
    }

    global.__znRunDetectWeb = function() {
        const fn = __getEntry("detectWeb");
        if (!fn) {
            return;
        }
        try {
            const ret = fn(__state.doc, __state.url);
            if (ret && typeof ret.then === "function") {
                ret.then(
                    function(v) {
                        if (v !== undefined && v !== null && v !== false) {
                            __state.detectedType = String(v);
                        }
                    },
                    function(err) {
                        __state.error = (err && err.message) ? err.message : String(err);
                    }
                );
            } else if (ret !== undefined && ret !== null && ret !== false) {
                __state.detectedType = String(ret);
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRunDetectImport = function() {
        __state.ioPos = 0;
        if (__state.rdfInitError) {
            return;
        }
        const fn = __getEntry("detectImport");
        if (!fn) {
            __state.detectedType = "import";
            return;
        }
        try {
            const ret = fn();
            if (ret && typeof ret.then === "function") {
                ret.then(
                    function(v) {
                        if (v) __state.detectedType = typeof v === "string" ? v : "import";
                    },
                    function(err) {
                        __state.error = (err && err.message) ? err.message : String(err);
                    }
                );
            } else if (ret) {
                __state.detectedType = typeof ret === "string" ? ret : "import";
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRunDoImport = function() {
        __state.ioPos = 0;
        const fn = __getEntry("doImport");
        if (!fn) {
            return;
        }
        try {
            const ret = fn();
            if (ret && typeof ret.then === "function") {
                ret.catch(function(err) {
                    __state.error = (err && err.message) ? err.message : String(err);
                });
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRunDoExport = function() {
        const fn = __getEntry("doExport");
        if (!fn) {
            return;
        }
        try {
            const ret = fn();
            if (ret && typeof ret.then === "function") {
                ret.catch(function(err) {
                    __state.error = (err && err.message) ? err.message : String(err);
                });
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRunDetectSearch = function() {
        const fn = __getEntry("detectSearch");
        if (!fn) {
            return;
        }
        try {
            const ret = fn(__state.searchItem);
            if (ret && typeof ret.then === "function") {
                ret.then(
                    function(v) {
                        if (v) __state.detectedType = typeof v === "string" ? v : "search";
                    },
                    function(err) {
                        __state.error = (err && err.message) ? err.message : String(err);
                    }
                );
            } else if (ret) {
                __state.detectedType = typeof ret === "string" ? ret : "search";
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRunDoSearch = function() {
        const fn = __getEntry("doSearch");
        if (!fn) {
            return;
        }
        try {
            const ret = fn(__state.searchItem);
            if (ret && typeof ret.then === "function") {
                ret.catch(function(err) {
                    __state.error = (err && err.message) ? err.message : String(err);
                });
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znHasDetectedType = function() {
        return typeof __state.detectedType === "string" && __state.detectedType.length > 0;
    };

    global.__znRunDoWeb = function() {
        const fn = __getEntry("doWeb");
        if (!fn) {
            return;
        }
        try {
            const ret = fn(__state.doc, __state.url);
            if (ret && typeof ret.then === "function") {
                ret.catch(function(err) {
                    __state.error = (err && err.message) ? err.message : String(err);
                });
            }
        } catch (err) {
            __state.error = (err && err.message) ? err.message : String(err);
        }
    };

    global.__znRecordAsyncError = function(msg) {
        __log("async error: " + msg);
    };

    global.__znSetupRequest = function(reqJson) {
        const req = JSON.parse(String(reqJson || "{}"));
        const mode = req.mode || "web";
        const id = req.translator_id || "";
        const label = req.translator_label || "";
        const displayOptsJson = req.display_opts_json || "{}";
        const minVersion = req.min_version || "";
        const dataMode = req.data_mode || "";
        if (mode === "import") {
            global.__znInitImportSession(id, label, req.text || "", displayOptsJson, minVersion, dataMode);
        } else if (mode === "export") {
            global.__znInitExportSession(id, label, req.items_json || "[]", displayOptsJson, minVersion, dataMode);
        } else if (mode === "search") {
            global.__znInitSearchSession(id, label, req.search_json || "{}", displayOptsJson);
        } else {
            global.__znInitSession(id, label, req.url || "", req.html || "", req.selected_keys_json || "null", displayOptsJson);
        }
        __state.pendingCode = String(req.code || "");
    };

    global.__znLoadPendingCode = function() {
        const code = __state.pendingCode;
        __state.pendingCode = "";
        global.__znLoadTranslatorCode(code);
    };

    global.__znRunDetectPhase = function() {
        if (__state.mode === "import") {
            global.__znRunDetectImport();
        } else if (__state.mode === "search") {
            global.__znRunDetectSearch();
        } else if (__state.mode === "web") {
            global.__znRunDetectWeb();
        }
    };

    global.__znRunDoPhase = function() {
        if (__state.mode === "export") {
            global.__znRunDoExport();
            return;
        }
        if (!global.__znHasDetectedType()) {
            return;
        }
        if (__state.mode === "import") {
            global.__znRunDoImport();
        } else if (__state.mode === "search") {
            global.__znRunDoSearch();
        } else if (__state.mode === "web") {
            global.__znRunDoWeb();
        }
    };

    global.__znCollectResult = function() {
        if (__state.mode === "export" && !__state.error && __state.exportOutput === "" &&
            (__state.dataMode === "rdf" || __state.dataMode === "rdf/xml" || __state.dataMode === "rdf/n3") &&
            Zotero.RDF && typeof Zotero.RDF.serialize === "function") {
            try {
                __state.exportOutput = Zotero.RDF.serialize(__state.dataMode);
            } catch (err) {
                __state.error = (err && err.message) ? err.message : String(err);
            }
        }
        return JSON.stringify({
            detected_type: __state.detectedType,
            items: __state.items,
            choices: __state.choices,
            export_output: __state.exportOutput,
            logs: __state.logs,
            error: __state.error,
        });
    };
})(globalThis);
