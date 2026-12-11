// SPDX-License-Identifier: Apache-2.0

import type { QuickJSHandle, QuickJSWASMModule } from "quickjs-emscripten-core";
import type {
	TranslatorExecutionContext,
	TranslatorExecutionResult,
	TranslatorJsRunner,
} from "./translators.ts";

/** Default QuickJS heap memory ceiling (16 MiB). */
export const DEFAULT_QUICKJS_MEMORY_LIMIT_BYTES = 16 * 1024 * 1024;

/** Default QuickJS call-stack ceiling (512 KiB). */
export const DEFAULT_QUICKJS_MAX_STACK_BYTES = 512 * 1024;

/** Default QuickJS execution timeout (3 seconds). */
export const DEFAULT_QUICKJS_TIMEOUT_MS = 3_000;

/** Default path inside the packaged MV3 extension bundle for the QuickJS WASM binary. */
export const QUICKJS_WASM_EXTENSION_PATH = "wasm/quickjs.wasm";

const MAX_DOM_NODES = 25_000;
const MAX_PENDING_JOB_PASSES = 64;

export interface QuickJsTranslatorOptions {
	/** Maximum JS heap memory allocated inside QuickJS (default 16 MiB). */
	memoryLimitBytes?: number;
	/** Maximum JS call-stack size inside QuickJS (default 512 KiB). */
	maxStackSizeBytes?: number;
	/** Execution timeout in milliseconds before interrupt abort (default 3000 ms). */
	timeoutMs?: number;
	/** Optional explicit WASM URL/path override (e.g. for custom packaging or tests). */
	wasmLocation?: string;
	/** Optional preloaded WASM binary override. */
	wasmBinary?: ArrayBuffer | (() => Promise<ArrayBuffer>);
}

// ---------------------------------------------------------------------------
// Leading JSON Header Block Scanner (shared with parseTranslatorHeader)
// ---------------------------------------------------------------------------

function skipLeadingWhitespaceAndComments(src: string, start: number): number {
	let i = start;
	const len = src.length;
	while (i < len) {
		const ch = src.charCodeAt(i);
		// Whitespace: space, tab, LF, CR, VT, FF
		if (ch === 32 || ch === 9 || ch === 10 || ch === 13 || ch === 11 || ch === 12) {
			i++;
			continue;
		}
		// Single-line comment //
		if (ch === 47 && i + 1 < len && src.charCodeAt(i + 1) === 47) {
			i += 2;
			while (i < len && src.charCodeAt(i) !== 10 && src.charCodeAt(i) !== 13) {
				i++;
			}
			continue;
		}
		// Block comment /* ... */
		if (ch === 47 && i + 1 < len && src.charCodeAt(i + 1) === 42) {
			const end = src.indexOf("*/", i + 2);
			if (end === -1) return len;
			i = end + 2;
			continue;
		}
		break;
	}
	return i;
}

/**
 * Locate the start/end character offsets of a Zotero translator's leading JSON
 * metadata block without calling `eval()`.
 */
export function findLeadingJsonBlockRange(
	source: string,
): { start: number; end: number } | null {
	if (typeof source !== "string" || source.length === 0) return null;
	let start = source.charCodeAt(0) === 0xfeff ? 1 : 0;
	start = skipLeadingWhitespaceAndComments(source, start);
	if (start >= source.length || source.charCodeAt(start) !== 123 /* '{' */) {
		return null;
	}

	let depth = 0;
	let inString = false;
	let escaped = false;

	for (let i = start; i < source.length; i++) {
		const ch = source.charCodeAt(i);
		if (inString) {
			if (escaped) {
				escaped = false;
			} else if (ch === 92 /* '\\' */) {
				escaped = true;
			} else if (ch === 34 /* '"' */) {
				inString = false;
			}
			continue;
		}

		if (ch === 34 /* '"' */) {
			inString = true;
		} else if (ch === 123 /* '{' */) {
			depth++;
		} else if (ch === 125 /* '}' */) {
			depth--;
			if (depth === 0) {
				return { start, end: i + 1 };
			}
			if (depth < 0) {
				return null;
			}
		}
	}

	return null;
}

/**
 * Strip the leading JSON metadata block from a Zotero `.js` translator so only
 * executable JavaScript statements remain for QuickJS evaluation.
 */
export function stripTranslatorHeader(source: string): string {
	const range = findLeadingJsonBlockRange(source);
	if (!range) return source;
	return source.slice(range.end);
}

// ---------------------------------------------------------------------------
// Lazy QuickJS-WASM Loader (Zero Startup Cost)
// ---------------------------------------------------------------------------

let cachedDefaultModule: QuickJSWASMModule | null = null;
let pendingDefaultModule: Promise<QuickJSWASMModule> | null = null;
let quickJsLoaded = false;

/** Returns `true` only after QuickJS-WASM has been lazily instantiated. */
export function isQuickJsLoaded(): boolean {
	return quickJsLoaded;
}

function isNodeOrBunRuntime(): boolean {
	const g = globalThis as Record<string, unknown>;
	if (typeof g.Bun !== "undefined") return true;
	const proc = g.process as { versions?: { node?: string }; type?: string } | undefined;
	return Boolean(proc?.versions?.node && proc.type !== "renderer");
}

function resolveDefaultWasmLocation(): string | undefined {
	if (isNodeOrBunRuntime()) {
		// In Bun/Node tests, let the Emscripten loader read the local package WASM file
		// from disk directly instead of hitting mocked `chrome.runtime.getURL` / `fetch`.
		return undefined;
	}
	const getURL = globalThis.chrome?.runtime?.getURL;
	if (typeof getURL === "function") {
		return getURL(QUICKJS_WASM_EXTENSION_PATH);
	}
	return undefined;
}

async function instantiateQuickJsModule(
	opts?: Pick<QuickJsTranslatorOptions, "wasmLocation" | "wasmBinary">,
): Promise<QuickJSWASMModule> {
	const [core, variantMod] = await Promise.all([
		import("quickjs-emscripten-core"),
		import("@jitl/quickjs-wasmfile-release-sync"),
	]);
	const baseVariant = variantMod.default;
	const wasmBinary = opts?.wasmBinary;
	const wasmLocation = opts?.wasmLocation ?? resolveDefaultWasmLocation();

	const variant =
		wasmBinary !== undefined || wasmLocation !== undefined
			? core.newVariant(baseVariant, {
					...(wasmBinary !== undefined ? { wasmBinary } : {}),
					...(wasmLocation !== undefined ? { wasmLocation } : {}),
				})
			: baseVariant;

	const mod = await core.newQuickJSWASMModuleFromVariant(variant);
	quickJsLoaded = true;
	return mod;
}

async function loadQuickJsModule(
	opts?: Pick<QuickJsTranslatorOptions, "wasmLocation" | "wasmBinary">,
): Promise<QuickJSWASMModule> {
	if (opts?.wasmBinary !== undefined || opts?.wasmLocation !== undefined) {
		return await instantiateQuickJsModule(opts);
	}
	if (cachedDefaultModule) {
		return cachedDefaultModule;
	}
	if (!pendingDefaultModule) {
		pendingDefaultModule = instantiateQuickJsModule()
			.then((mod) => {
				cachedDefaultModule = mod;
				return mod;
			})
			.catch((err) => {
				pendingDefaultModule = null;
				throw err;
			});
	}
	return await pendingDefaultModule;
}

// ---------------------------------------------------------------------------
// Clean-Room Lightweight HTML -> Compact DOM AST Parser (Host Side)
// ---------------------------------------------------------------------------

interface SerializedElementNode {
	t: string;
	a?: Record<string, string>;
	c?: Array<SerializedElementNode | string>;
}

const VOID_ELEMENTS = new Set([
	"area",
	"base",
	"br",
	"col",
	"embed",
	"hr",
	"img",
	"input",
	"link",
	"meta",
	"param",
	"source",
	"track",
	"wbr",
]);

const RAW_TEXT_ELEMENTS = new Set(["script", "style", "title", "textarea", "xmp"]);

const NAMED_HTML_ENTITIES: Record<string, string> = {
	amp: "&",
	lt: "<",
	gt: ">",
	quot: '"',
	apos: "'",
	nbsp: "\u00a0",
	ndash: "\u2013",
	mdash: "\u2014",
	lsquo: "\u2018",
	rsquo: "\u2019",
	ldquo: "\u201c",
	rdquo: "\u201d",
	hellip: "\u2026",
	copy: "\u00a9",
	reg: "\u00ae",
	trade: "\u2122",
	middot: "\u00b7",
};

function decodeHtmlEntities(input: string): string {
	if (!input || !input.includes("&")) return input;
	return input.replace(/&(?:#(\d+)|#x([0-9a-fA-F]+)|([a-zA-Z][a-zA-Z0-9]+));/g, (full, dec, hex, name) => {
		if (dec) {
			const cp = Number.parseInt(dec, 10);
			if (Number.isFinite(cp) && cp >= 0 && cp <= 0x10ffff) {
				return String.fromCodePoint(cp);
			}
			return full;
		}
		if (hex) {
			const cp = Number.parseInt(hex, 16);
			if (Number.isFinite(cp) && cp >= 0 && cp <= 0x10ffff) {
				return String.fromCodePoint(cp);
			}
			return full;
		}
		if (name) {
			const mapped = NAMED_HTML_ENTITIES[name.toLowerCase()];
			if (mapped !== undefined) return mapped;
		}
		return full;
	});
}

function isTagNameStart(ch: number): boolean {
	return (ch >= 65 && ch <= 90) || (ch >= 97 && ch <= 122);
}

function isTagNameChar(ch: number): boolean {
	return (
		(ch >= 65 && ch <= 90) ||
		(ch >= 97 && ch <= 122) ||
		(ch >= 48 && ch <= 57) ||
		ch === 45 || // -
		ch === 95 || // _
		ch === 58 // :
	);
}

function isWhitespaceChar(ch: number): boolean {
	return ch === 32 || ch === 9 || ch === 10 || ch === 13 || ch === 12;
}

function parseAttributes(raw: string): { attrs: Record<string, string>; selfClosing: boolean } {
	const attrs: Record<string, string> = {};
	let i = 0;
	const len = raw.length;
	let selfClosing = false;

	while (i < len) {
		while (i < len && isWhitespaceChar(raw.charCodeAt(i))) i++;
		if (i >= len) break;
		if (raw.charCodeAt(i) === 47 /* '/' */) {
			if (i + 1 >= len || raw.slice(i + 1).trim().length === 0) {
				selfClosing = true;
			}
			i++;
			continue;
		}

		const nameStart = i;
		while (
			i < len &&
			!isWhitespaceChar(raw.charCodeAt(i)) &&
			raw.charCodeAt(i) !== 61 /* '=' */ &&
			raw.charCodeAt(i) !== 47 /* '/' */
		) {
			i++;
		}
		const name = raw.slice(nameStart, i).toLowerCase();
		if (!name) {
			i++;
			continue;
		}

		while (i < len && isWhitespaceChar(raw.charCodeAt(i))) i++;
		let value = "";
		if (i < len && raw.charCodeAt(i) === 61 /* '=' */) {
			i++;
			while (i < len && isWhitespaceChar(raw.charCodeAt(i))) i++;
			if (i < len) {
				const quote = raw.charCodeAt(i);
				if (quote === 34 /* '"' */ || quote === 39 /* "'" */) {
					i++;
					const valStart = i;
					while (i < len && raw.charCodeAt(i) !== quote) i++;
					value = decodeHtmlEntities(raw.slice(valStart, i));
					if (i < len && raw.charCodeAt(i) === quote) i++;
				} else {
					const valStart = i;
					while (i < len && !isWhitespaceChar(raw.charCodeAt(i))) {
						if (raw.charCodeAt(i) === 47 && i + 1 === len) {
							selfClosing = true;
							break;
						}
						i++;
					}
					value = decodeHtmlEntities(raw.slice(valStart, i));
				}
			}
		}

		if (!(name in attrs)) {
			attrs[name] = value;
		}
	}

	return { attrs, selfClosing };
}

function findTagClose(html: string, start: number): number {
	let quote = 0;
	for (let i = start; i < html.length; i++) {
		const ch = html.charCodeAt(i);
		if (quote !== 0) {
			if (ch === quote) quote = 0;
			continue;
		}
		if (ch === 34 || ch === 39) {
			quote = ch;
		} else if (ch === 62 /* '>' */) {
			return i;
		}
	}
	return -1;
}

function parseHtmlToAst(html: string): SerializedElementNode {
	const root: SerializedElementNode = { t: "#document", c: [] };
	if (!html) return root;

	const stack: SerializedElementNode[] = [root];
	let nodeCount = 0;
	let pos = 0;
	const len = html.length;

	const pushChild = (parent: SerializedElementNode, child: SerializedElementNode | string) => {
		if (!parent.c) parent.c = [];
		parent.c.push(child);
	};

	while (pos < len && nodeCount < MAX_DOM_NODES) {
		const lt = html.indexOf("<", pos);
		if (lt === -1) {
			const tail = decodeHtmlEntities(html.slice(pos));
			if (tail) pushChild(stack[stack.length - 1]!, tail);
			break;
		}

		if (lt > pos) {
			const text = decodeHtmlEntities(html.slice(pos, lt));
			if (text) pushChild(stack[stack.length - 1]!, text);
		}

		// Comment <!-- ... -->
		if (html.startsWith("<!--", lt)) {
			const endComment = html.indexOf("-->", lt + 4);
			pos = endComment === -1 ? len : endComment + 3;
			continue;
		}

		// CDATA <![CDATA[ ... ]]>
		if (html.startsWith("<![CDATA[", lt)) {
			const endCdata = html.indexOf("]]>", lt + 9);
			const content = endCdata === -1 ? html.slice(lt + 9) : html.slice(lt + 9, endCdata);
			if (content) pushChild(stack[stack.length - 1]!, content);
			pos = endCdata === -1 ? len : endCdata + 3;
			continue;
		}

		// Declaration <!DOCTYPE ...> or processing instruction <?...?>
		const nextCh = lt + 1 < len ? html.charCodeAt(lt + 1) : 0;
		if (nextCh === 33 /* '!' */ || nextCh === 63 /* '?' */) {
			const gt = html.indexOf(">", lt + 2);
			pos = gt === -1 ? len : gt + 1;
			continue;
		}

		// Closing tag </tag>
		if (nextCh === 47 /* '/' */) {
			const gt = html.indexOf(">", lt + 2);
			if (gt === -1) {
				pos = len;
				break;
			}
			const closeTag = html.slice(lt + 2, gt).trim().toLowerCase().split(/\s+/, 1)[0] ?? "";
			if (closeTag) {
				for (let s = stack.length - 1; s >= 1; s--) {
					if (stack[s]!.t === closeTag) {
						stack.length = s;
						break;
					}
				}
			}
			pos = gt + 1;
			continue;
		}

		// Not a tag name start -> treat '<' as literal text
		if (!isTagNameStart(nextCh)) {
			pushChild(stack[stack.length - 1]!, "<");
			pos = lt + 1;
			continue;
		}

		let nameEnd = lt + 1;
		while (nameEnd < len && isTagNameChar(html.charCodeAt(nameEnd))) {
			nameEnd++;
		}
		const tagName = html.slice(lt + 1, nameEnd).toLowerCase();
		const gt = findTagClose(html, nameEnd);
		if (gt === -1) {
			pos = len;
			break;
		}

		const attrRaw = html.slice(nameEnd, gt);
		const { attrs, selfClosing } = parseAttributes(attrRaw);

		const el: SerializedElementNode = { t: tagName };
		if (Object.keys(attrs).length > 0) {
			el.a = attrs;
		}

		pushChild(stack[stack.length - 1]!, el);
		nodeCount++;
		pos = gt + 1;

		if (RAW_TEXT_ELEMENTS.has(tagName) && !selfClosing) {
			const closeRe = new RegExp(`</${tagName}\\s*>`, "i");
			const rest = html.slice(pos);
			const m = closeRe.exec(rest);
			const rawContent = m ? rest.slice(0, m.index) : rest;
			pos = m ? pos + m.index + m[0].length : len;

			const keepRaw =
				tagName === "title" ||
				tagName === "textarea" ||
				(tagName === "script" &&
					typeof attrs.type === "string" &&
					/json/i.test(attrs.type));
			if (keepRaw && rawContent) {
				el.c = [tagName === "title" || tagName === "textarea" ? decodeHtmlEntities(rawContent) : rawContent];
			}
			continue;
		}

		if (!selfClosing && !VOID_ELEMENTS.has(tagName)) {
			stack.push(el);
		}
	}

	return root;
}

function buildLocationObject(url: string): Record<string, string> {
	try {
		const u = new URL(url);
		return {
			href: u.href,
			protocol: u.protocol,
			host: u.host,
			hostname: u.hostname,
			port: u.port,
			pathname: u.pathname,
			search: u.search,
			hash: u.hash,
			origin: u.origin,
		};
	} catch {
		return {
			href: url,
			protocol: "",
			host: "",
			hostname: "",
			port: "",
			pathname: "",
			search: "",
			hash: "",
			origin: "",
		};
	}
}

// ---------------------------------------------------------------------------
// Clean-Room Zotero Translator Runtime Bootstrap (evaluated inside QuickJS)
// ---------------------------------------------------------------------------

const QUICKJS_ZOTERO_SHIM_JS = `
(function(global) {
  "use strict";

  var __collectedItems = [];
  var __debugLog = [];
  var __doc = null;
  var __url = "";

  var ENTITY_MAP = {
    amp: "&", lt: "<", gt: ">", quot: '"', apos: "'",
    nbsp: "\\u00a0", ndash: "\\u2013", mdash: "\\u2014",
    lsquo: "\\u2018", rsquo: "\\u2019", ldquo: "\\u201c", rdquo: "\\u201d",
    hellip: "\\u2026", copy: "\\u00a9", reg: "\\u00ae", trade: "\\u2122"
  };

  function unescapeHTML(str) {
    if (str == null) return "";
    return String(str).replace(/&(?:#(\\d+)|#x([0-9a-fA-F]+)|([a-zA-Z][a-zA-Z0-9]+));/g, function(m, dec, hex, name) {
      if (dec) {
        var cp = parseInt(dec, 10);
        return (cp >= 0 && cp <= 0x10ffff) ? String.fromCodePoint(cp) : m;
      }
      if (hex) {
        var hcp = parseInt(hex, 16);
        return (hcp >= 0 && hcp <= 0x10ffff) ? String.fromCodePoint(hcp) : m;
      }
      var mapped = ENTITY_MAP[name.toLowerCase()];
      return mapped !== undefined ? mapped : m;
    });
  }

  function trim(str) {
    if (str == null) return "";
    return String(str).replace(/^\\s+|\\s+$/g, "");
  }

  function trimInternal(str) {
    if (str == null) return "";
    return String(str).replace(/\\s+/g, " ").replace(/^ | $/g, "");
  }

  function superCleanString(str) {
    if (str == null) return "";
    var s = trimInternal(unescapeHTML(String(str)));
    return s.replace(/^[\\s,.;:!?()\\[\\]{}"'\\u201c\\u201d\\u2018\\u2019\\-\\u2013\\u2014]+|[\\s,.;:!?()\\[\\]{}"'\\u201c\\u201d\\u2018\\u2019\\-\\u2013\\u2014]+$/g, "");
  }

  function cleanAuthor(author, type, useComma) {
    var creatorType = type || "author";
    if (author == null) {
      return { firstName: "", lastName: "", creatorType: creatorType };
    }
    var cleaned = trimInternal(unescapeHTML(String(author)))
      .replace(/^by\\s+/i, "")
      .replace(/^[\\s,;:]+|[\\s,;:]+$/g, "");
    if (!cleaned) {
      return { firstName: "", lastName: "", creatorType: creatorType };
    }

    var commaIdx = cleaned.indexOf(",");
    if (useComma || commaIdx !== -1) {
      if (commaIdx !== -1) {
        var last = trim(cleaned.slice(0, commaIdx));
        var first = trim(cleaned.slice(commaIdx + 1));
        return { firstName: first, lastName: last, creatorType: creatorType };
      }
    }

    var parts = cleaned.split(/\\s+/);
    if (parts.length === 1) {
      return { lastName: parts[0], creatorType: creatorType, fieldMode: 1 };
    }
    var lastName = parts.pop();
    var firstName = parts.join(" ");
    return { firstName: firstName, lastName: lastName, creatorType: creatorType };
  }

  var MONTHS = {
    jan: "01", january: "01",
    feb: "02", february: "02",
    mar: "03", march: "03",
    apr: "04", april: "04",
    may: "05",
    jun: "06", june: "06",
    jul: "07", july: "07",
    aug: "08", august: "08",
    sep: "09", sept: "09", september: "09",
    oct: "10", october: "10",
    nov: "11", november: "11",
    dec: "12", december: "12"
  };

  function pad2(n) {
    var s = String(Number(n));
    return s.length < 2 ? "0" + s : s;
  }

  function strToISO(str) {
    if (str == null) return "";
    var s = trimInternal(String(str));
    if (!s) return "";

    var isoFull = s.match(/^(\\d{4})[-/](\\d{1,2})[-/](\\d{1,2})(?:[T\\s].*)?$/);
    if (isoFull) {
      return isoFull[1] + "-" + pad2(isoFull[2]) + "-" + pad2(isoFull[3]);
    }
    var isoYm = s.match(/^(\\d{4})[-/](\\d{1,2})$/);
    if (isoYm) {
      return isoYm[1] + "-" + pad2(isoYm[2]);
    }
    var mdy = s.match(/^([A-Za-z]+)\\.?\\s+(\\d{1,2})(?:st|nd|rd|th)?,?\\s+(\\d{4})$/i);
    if (mdy && MONTHS[mdy[1].toLowerCase()]) {
      return mdy[3] + "-" + MONTHS[mdy[1].toLowerCase()] + "-" + pad2(mdy[2]);
    }
    var dmy = s.match(/^(\\d{1,2})(?:st|nd|rd|th)?\\s+([A-Za-z]+)\\.?,?\\s+(\\d{4})$/i);
    if (dmy && MONTHS[dmy[2].toLowerCase()]) {
      return dmy[3] + "-" + MONTHS[dmy[2].toLowerCase()] + "-" + pad2(dmy[1]);
    }
    var my = s.match(/^([A-Za-z]+)\\.?,?\\s+(\\d{4})$/i);
    if (my && MONTHS[my[1].toLowerCase()]) {
      return my[2] + "-" + MONTHS[my[1].toLowerCase()];
    }
    var usSlash = s.match(/^(\\d{1,2})\\/(\\d{1,2})\\/(\\d{4})$/);
    if (usSlash) {
      return usSlash[3] + "-" + pad2(usSlash[1]) + "-" + pad2(usSlash[2]);
    }
    var yearOnly = s.match(/\\b((?:1[5-9]|20)\\d{2})\\b/);
    if (yearOnly) {
      return yearOnly[1];
    }
    return s;
  }

  function cleanDOI(str) {
    if (str == null) return null;
    var m = String(str).match(/10\\.\\d{4,9}\\/[^\\s"<>]+/);
    return m ? m[0].replace(/[.,;)]+$/, "") : null;
  }

  function cleanISBN(str) {
    if (str == null) return null;
    var digits = String(str).replace(/[^0-9Xx]/g, "").toUpperCase();
    if (digits.length === 13 || digits.length === 10) return digits;
    return null;
  }

  function cleanISSN(str) {
    if (str == null) return null;
    var m = String(str).match(/\\b(\\d{4})-?(\\d{3}[\\dXx])\\b/);
    return m ? m[1] + "-" + m[2].toUpperCase() : null;
  }

  function cleanTags(tag) {
    return trimInternal(unescapeHTML(tag));
  }

  // ---- Lightweight DOM Nodes ----

  function resolveRelativeHref(raw, baseLoc) {
    if (!raw) return "";
    if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(raw) || raw.indexOf("//") === 0) {
      if (raw.indexOf("//") === 0 && baseLoc && baseLoc.protocol) {
        return baseLoc.protocol + raw;
      }
      return raw;
    }
    if (!baseLoc || !baseLoc.origin) return raw;
    if (raw.charAt(0) === "/") return baseLoc.origin + raw;
    var basePath = baseLoc.pathname || "/";
    var dir = basePath.slice(0, basePath.lastIndexOf("/") + 1);
    return baseLoc.origin + dir + raw;
  }

  function TextNode(text, parent) {
    this.nodeType = 3;
    this.nodeName = "#text";
    this.nodeValue = text;
    this.data = text;
    this.textContent = text;
    this.parentNode = parent || null;
  }

  function AttrNode(name, value, owner) {
    this.nodeType = 2;
    this.name = name;
    this.nodeName = name;
    this.value = value;
    this.nodeValue = value;
    this.textContent = value;
    this.ownerElement = owner || null;
  }

  function ClassList(el) {
    this._el = el;
  }
  ClassList.prototype._tokens = function() {
    var raw = this._el.getAttribute("class") || "";
    return raw ? trim(raw).split(/\\s+/).filter(Boolean) : [];
  };
  ClassList.prototype.contains = function(cls) {
    return this._tokens().indexOf(String(cls)) !== -1;
  };
  Object.defineProperty(ClassList.prototype, "length", {
    get: function() { return this._tokens().length; }
  });

  function collectText(node, skipScriptStyle) {
    if (!node) return "";
    if (node.nodeType === 3) return node.nodeValue || "";
    if (skipScriptStyle && node.nodeType === 1 && (node._tag === "script" || node._tag === "style")) {
      return "";
    }
    var out = "";
    var kids = node.childNodes || [];
    for (var i = 0; i < kids.length; i++) {
      out += collectText(kids[i], skipScriptStyle);
    }
    return out;
  }

  function ElementNode(tag, attrs, parent, ownerDocument) {
    this.nodeType = 1;
    this._tag = tag;
    this.tagName = tag.toUpperCase();
    this.nodeName = this.tagName;
    this.localName = tag;
    this._attrs = attrs || {};
    this.parentNode = parent || null;
    this.ownerDocument = ownerDocument || null;
    this.childNodes = [];
    this.children = [];
    this.classList = new ClassList(this);
  }

  Object.defineProperty(ElementNode.prototype, "parentElement", {
    get: function() {
      return this.parentNode && this.parentNode.nodeType === 1 ? this.parentNode : null;
    }
  });
  Object.defineProperty(ElementNode.prototype, "firstChild", {
    get: function() { return this.childNodes[0] || null; }
  });
  Object.defineProperty(ElementNode.prototype, "lastChild", {
    get: function() { return this.childNodes[this.childNodes.length - 1] || null; }
  });
  Object.defineProperty(ElementNode.prototype, "firstElementChild", {
    get: function() { return this.children[0] || null; }
  });
  Object.defineProperty(ElementNode.prototype, "lastElementChild", {
    get: function() { return this.children[this.children.length - 1] || null; }
  });
  Object.defineProperty(ElementNode.prototype, "nextElementSibling", {
    get: function() {
      if (!this.parentNode || !this.parentNode.children) return null;
      var siblings = this.parentNode.children;
      var idx = siblings.indexOf(this);
      return idx >= 0 && idx + 1 < siblings.length ? siblings[idx + 1] : null;
    }
  });
  Object.defineProperty(ElementNode.prototype, "previousElementSibling", {
    get: function() {
      if (!this.parentNode || !this.parentNode.children) return null;
      var siblings = this.parentNode.children;
      var idx = siblings.indexOf(this);
      return idx > 0 ? siblings[idx - 1] : null;
    }
  });
  Object.defineProperty(ElementNode.prototype, "textContent", {
    get: function() { return collectText(this, false); }
  });
  Object.defineProperty(ElementNode.prototype, "innerText", {
    get: function() { return collectText(this, true); }
  });
  Object.defineProperty(ElementNode.prototype, "id", {
    get: function() { return this.getAttribute("id") || ""; }
  });
  Object.defineProperty(ElementNode.prototype, "className", {
    get: function() { return this.getAttribute("class") || ""; }
  });
  Object.defineProperty(ElementNode.prototype, "href", {
    get: function() {
      var raw = this.getAttribute("href");
      if (raw === null) return "";
      return resolveRelativeHref(raw, this.ownerDocument && this.ownerDocument.location);
    }
  });
  Object.defineProperty(ElementNode.prototype, "src", {
    get: function() {
      var raw = this.getAttribute("src");
      if (raw === null) return "";
      return resolveRelativeHref(raw, this.ownerDocument && this.ownerDocument.location);
    }
  });
  Object.defineProperty(ElementNode.prototype, "content", {
    get: function() { return this.getAttribute("content") || ""; }
  });
  Object.defineProperty(ElementNode.prototype, "name", {
    get: function() { return this.getAttribute("name") || ""; }
  });
  Object.defineProperty(ElementNode.prototype, "value", {
    get: function() { return this.getAttribute("value") || ""; }
  });
  Object.defineProperty(ElementNode.prototype, "rel", {
    get: function() { return this.getAttribute("rel") || ""; }
  });
  Object.defineProperty(ElementNode.prototype, "type", {
    get: function() { return this.getAttribute("type") || ""; }
  });
  Object.defineProperty(ElementNode.prototype, "attributes", {
    get: function() {
      var list = [];
      var keys = Object.keys(this._attrs);
      for (var i = 0; i < keys.length; i++) {
        list.push(new AttrNode(keys[i], this._attrs[keys[i]], this));
      }
      return list;
    }
  });

  ElementNode.prototype.getAttribute = function(name) {
    if (name == null) return null;
    var key = String(name).toLowerCase();
    return Object.prototype.hasOwnProperty.call(this._attrs, key) ? this._attrs[key] : null;
  };
  ElementNode.prototype.hasAttribute = function(name) {
    return this.getAttribute(name) !== null;
  };
  ElementNode.prototype.getElementsByTagName = function(tag) {
    return findByTagName(this, tag);
  };
  ElementNode.prototype.getElementsByClassName = function(classes) {
    return findByClassName(this, classes);
  };
  ElementNode.prototype.querySelector = function(sel) {
    var all = queryAll(this, sel, true);
    return all.length > 0 ? all[0] : null;
  };
  ElementNode.prototype.querySelectorAll = function(sel) {
    return queryAll(this, sel, false);
  };
  ElementNode.prototype.matches = function(sel) {
    return matchesSelectorList(this, sel);
  };
  ElementNode.prototype.closest = function(sel) {
    var cur = this;
    while (cur && cur.nodeType === 1) {
      if (matchesSelectorList(cur, sel)) return cur;
      cur = cur.parentElement;
    }
    return null;
  };

  function walkElements(root, visit) {
    var kids = root.children || [];
    for (var i = 0; i < kids.length; i++) {
      var child = kids[i];
      if (visit(child) === false) return false;
      if (walkElements(child, visit) === false) return false;
    }
    return true;
  }

  function findByTagName(root, tag) {
    var want = String(tag || "").toLowerCase();
    var out = [];
    walkElements(root, function(el) {
      if (want === "*" || el._tag === want) out.push(el);
    });
    return out;
  }

  function findByClassName(root, classNames) {
    var wanted = trim(String(classNames || "")).split(/\\s+/).filter(Boolean);
    if (wanted.length === 0) return [];
    var out = [];
    walkElements(root, function(el) {
      var tokens = el.classList._tokens();
      for (var i = 0; i < wanted.length; i++) {
        if (tokens.indexOf(wanted[i]) === -1) return;
      }
      out.push(el);
    });
    return out;
  }

  // ---- Clean-Room CSS Selector Engine ----

  function splitTopLevel(str, delimChar) {
    var parts = [];
    var cur = "";
    var bracketDepth = 0;
    var parenDepth = 0;
    var quote = "";
    for (var i = 0; i < str.length; i++) {
      var ch = str.charAt(i);
      if (quote) {
        cur += ch;
        if (ch === "\\\\" && i + 1 < str.length) {
          cur += str.charAt(++i);
        } else if (ch === quote) {
          quote = "";
        }
        continue;
      }
      if (ch === '"' || ch === "'") {
        quote = ch;
        cur += ch;
      } else if (ch === "[") {
        bracketDepth++;
        cur += ch;
      } else if (ch === "]") {
        bracketDepth = Math.max(0, bracketDepth - 1);
        cur += ch;
      } else if (ch === "(") {
        parenDepth++;
        cur += ch;
      } else if (ch === ")") {
        parenDepth = Math.max(0, parenDepth - 1);
        cur += ch;
      } else if (ch === delimChar && bracketDepth === 0 && parenDepth === 0) {
        parts.push(cur);
        cur = "";
      } else {
        cur += ch;
      }
    }
    if (cur.length > 0 || parts.length > 0) parts.push(cur);
    return parts;
  }

  function tokenizeSelector(selector) {
    var tokens = [];
    var i = 0;
    var s = trim(selector);
    var len = s.length;
    while (i < len) {
      var sawSpace = false;
      while (i < len && /\\s/.test(s.charAt(i))) {
        sawSpace = true;
        i++;
      }
      if (i >= len) break;
      var ch = s.charAt(i);
      if (ch === ">" || ch === "+" || ch === "~") {
        tokens.push({ type: "comb", value: ch });
        i++;
        continue;
      }
      if (sawSpace && tokens.length > 0 && tokens[tokens.length - 1].type !== "comb") {
        tokens.push({ type: "comb", value: " " });
      }
      var start = i;
      var bracketDepth = 0;
      var parenDepth = 0;
      var quote = "";
      while (i < len) {
        var c = s.charAt(i);
        if (quote) {
          if (c === "\\\\" && i + 1 < len) { i += 2; continue; }
          if (c === quote) quote = "";
          i++;
          continue;
        }
        if (c === '"' || c === "'") { quote = c; i++; continue; }
        if (c === "[") { bracketDepth++; i++; continue; }
        if (c === "]") { bracketDepth = Math.max(0, bracketDepth - 1); i++; continue; }
        if (c === "(") { parenDepth++; i++; continue; }
        if (c === ")") { parenDepth = Math.max(0, parenDepth - 1); i++; continue; }
        if (bracketDepth === 0 && parenDepth === 0 && (/\\s/.test(c) || c === ">" || c === "+" || c === "~")) {
          break;
        }
        i++;
      }
      tokens.push({ type: "compound", value: s.slice(start, i) });
    }
    return tokens;
  }

  function parseCompound(compound) {
    var res = { tag: null, id: null, classes: [], attrs: [], pseudos: [] };
    var i = 0;
    var len = compound.length;

    while (i < len) {
      var ch = compound.charAt(i);
      if (ch === "*") {
        res.tag = "*";
        i++;
      } else if (ch === "#") {
        i++;
        var idStart = i;
        while (i < len && !/[.#\\[:]/.test(compound.charAt(i))) i++;
        res.id = compound.slice(idStart, i);
      } else if (ch === ".") {
        i++;
        var clsStart = i;
        while (i < len && !/[.#\\[:]/.test(compound.charAt(i))) i++;
        res.classes.push(compound.slice(clsStart, i));
      } else if (ch === "[") {
        i++;
        var attrStart = i;
        var q = "";
        while (i < len) {
          var c = compound.charAt(i);
          if (q) {
            if (c === "\\\\" && i + 1 < len) { i += 2; continue; }
            if (c === q) q = "";
            i++;
            continue;
          }
          if (c === '"' || c === "'") { q = c; i++; continue; }
          if (c === "]") break;
          i++;
        }
        var inner = trim(compound.slice(attrStart, i));
        if (i < len && compound.charAt(i) === "]") i++;
        var m = inner.match(/^([^\\s=~|^$*]+)(?:\\s*([~|^$*]?=)\\s*(?:"([^"]*)"|'([^']*)'|([^\\s\\]]+))(?:\\s+([iI]))?)?$/);
        if (m) {
          res.attrs.push({
            name: m[1].toLowerCase(),
            op: m[2] || null,
            value: m[3] !== undefined ? m[3] : (m[4] !== undefined ? m[4] : (m[5] !== undefined ? m[5] : null)),
            ci: Boolean(m[6])
          });
        }
      } else if (ch === ":") {
        i++;
        if (i < len && compound.charAt(i) === ":") i++;
        var pStart = i;
        while (i < len && !/[.#\\[(:]/.test(compound.charAt(i))) i++;
        var pName = compound.slice(pStart, i).toLowerCase();
        var pArg = null;
        if (i < len && compound.charAt(i) === "(") {
          i++;
          var argStart = i;
          var depth = 1;
          while (i < len && depth > 0) {
            if (compound.charAt(i) === "(") depth++;
            else if (compound.charAt(i) === ")") depth--;
            if (depth > 0) i++;
          }
          pArg = trim(compound.slice(argStart, i));
          if (i < len && compound.charAt(i) === ")") i++;
        }
        res.pseudos.push({ name: pName, arg: pArg });
      } else {
        var tStart = i;
        while (i < len && !/[.#\\[:]/.test(compound.charAt(i))) i++;
        res.tag = compound.slice(tStart, i).toLowerCase();
      }
    }
    return res;
  }

  function matchesCompound(el, parsed) {
    if (!el || el.nodeType !== 1) return false;
    if (parsed.tag && parsed.tag !== "*" && el._tag !== parsed.tag) return false;
    if (parsed.id !== null && el.getAttribute("id") !== parsed.id) return false;

    if (parsed.classes.length > 0) {
      var tokens = el.classList._tokens();
      for (var c = 0; c < parsed.classes.length; c++) {
        if (tokens.indexOf(parsed.classes[c]) === -1) return false;
      }
    }

    for (var a = 0; a < parsed.attrs.length; a++) {
      var rule = parsed.attrs[a];
      var rawVal = el.getAttribute(rule.name);
      if (rawVal === null) return false;
      if (!rule.op) continue;
      var actual = rule.ci ? rawVal.toLowerCase() : rawVal;
      var expected = rule.ci ? String(rule.value).toLowerCase() : String(rule.value);
      if (rule.op === "=") {
        if (actual !== expected) return false;
      } else if (rule.op === "~=") {
        if (!expected || actual.split(/\\s+/).indexOf(expected) === -1) return false;
      } else if (rule.op === "|=") {
        if (actual !== expected && actual.indexOf(expected + "-") !== 0) return false;
      } else if (rule.op === "^=") {
        if (!expected || actual.indexOf(expected) !== 0) return false;
      } else if (rule.op === "$=") {
        if (!expected || actual.slice(-expected.length) !== expected) return false;
      } else if (rule.op === "*=") {
        if (!expected || actual.indexOf(expected) === -1) return false;
      }
    }

    for (var p = 0; p < parsed.pseudos.length; p++) {
      var ps = parsed.pseudos[p];
      var siblings = el.parentNode && el.parentNode.children ? el.parentNode.children : [el];
      var idx = siblings.indexOf(el);
      if (ps.name === "first-child") {
        if (idx !== 0) return false;
      } else if (ps.name === "last-child") {
        if (idx !== siblings.length - 1) return false;
      } else if (ps.name === "first-of-type") {
        var firstIdx = -1;
        for (var s = 0; s < siblings.length; s++) {
          if (siblings[s]._tag === el._tag) { firstIdx = s; break; }
        }
        if (idx !== firstIdx) return false;
      } else if (ps.name === "nth-child") {
        var n = parseInt(ps.arg, 10);
        if (!isNaN(n) && idx + 1 !== n) return false;
      } else if (ps.name === "empty") {
        if (el.childNodes.length > 0) return false;
      } else if (ps.name === "not" && ps.arg) {
        if (matchesSelectorList(el, ps.arg)) return false;
      }
    }

    return true;
  }

  function matchesTokensAt(el, tokens, tokenIdx) {
    var tok = tokens[tokenIdx];
    if (!tok || tok.type !== "compound") return false;
    if (!matchesCompound(el, tok.parsed)) return false;
    if (tokenIdx === 0) return true;

    var comb = tokens[tokenIdx - 1];
    var prevIdx = tokenIdx - 2;
    if (comb.value === ">") {
      return el.parentElement ? matchesTokensAt(el.parentElement, tokens, prevIdx) : false;
    }
    if (comb.value === " ") {
      var anc = el.parentElement;
      while (anc) {
        if (matchesTokensAt(anc, tokens, prevIdx)) return true;
        anc = anc.parentElement;
      }
      return false;
    }
    if (comb.value === "+") {
      return el.previousElementSibling ? matchesTokensAt(el.previousElementSibling, tokens, prevIdx) : false;
    }
    if (comb.value === "~") {
      var sib = el.previousElementSibling;
      while (sib) {
        if (matchesTokensAt(sib, tokens, prevIdx)) return true;
        sib = sib.previousElementSibling;
      }
      return false;
    }
    return false;
  }

  function compileSelectorList(selector) {
    var rawList = splitTopLevel(String(selector || ""), ",");
    var compiled = [];
    for (var i = 0; i < rawList.length; i++) {
      var s = trim(rawList[i]);
      if (!s) continue;
      var tokens = tokenizeSelector(s);
      for (var t = 0; t < tokens.length; t++) {
        if (tokens[t].type === "compound") {
          tokens[t].parsed = parseCompound(tokens[t].value);
        }
      }
      if (tokens.length > 0) compiled.push(tokens);
    }
    return compiled;
  }

  function matchesSelectorList(el, selector) {
    var list = compileSelectorList(selector);
    for (var i = 0; i < list.length; i++) {
      if (matchesTokensAt(el, list[i], list[i].length - 1)) return true;
    }
    return false;
  }

  function queryAll(root, selector, firstOnly) {
    var list = compileSelectorList(selector);
    if (list.length === 0) return [];
    var results = [];
    walkElements(root, function(el) {
      for (var i = 0; i < list.length; i++) {
        if (matchesTokensAt(el, list[i], list[i].length - 1)) {
          results.push(el);
          if (firstOnly) return false;
          break;
        }
      }
    });
    return results;
  }

  // ---- Clean-Room XPath Engine ----

  function parseXPathSteps(expr) {
    var steps = [];
    var i = 0;
    var s = trim(expr);
    var len = s.length;

    if (s.indexOf(".//") === 0) {
      i = 1; // let next loop see '//' as relative descendant
    } else if (s.indexOf("./") === 0) {
      i = 1;
    }

    var isAbsolute = s.charAt(0) === "/";

    while (i < len) {
      var descendant = false;
      if (s.slice(i, i + 2) === "//") {
        descendant = true;
        i += 2;
      } else if (s.charAt(i) === "/") {
        i += 1;
      }
      if (i >= len) break;

      var start = i;
      var bracketDepth = 0;
      var parenDepth = 0;
      var quote = "";
      while (i < len) {
        var ch = s.charAt(i);
        if (quote) {
          if (ch === quote) quote = "";
          i++;
          continue;
        }
        if (ch === '"' || ch === "'") { quote = ch; i++; continue; }
        if (ch === "[") { bracketDepth++; i++; continue; }
        if (ch === "]") { bracketDepth = Math.max(0, bracketDepth - 1); i++; continue; }
        if (ch === "(") { parenDepth++; i++; continue; }
        if (ch === ")") { parenDepth = Math.max(0, parenDepth - 1); i++; continue; }
        if (bracketDepth === 0 && parenDepth === 0 && ch === "/") break;
        i++;
      }

      var rawStep = trim(s.slice(start, i));
      if (!rawStep) continue;

      // Extract predicates [...][...]
      var predicates = [];
      var baseEnd = rawStep.length;
      var bIdx = -1;
      var q2 = "";
      var p2 = 0;
      for (var k = 0; k < rawStep.length; k++) {
        var c = rawStep.charAt(k);
        if (q2) { if (c === q2) q2 = ""; continue; }
        if (c === '"' || c === "'") { q2 = c; continue; }
        if (c === "(") { p2++; continue; }
        if (c === ")") { p2 = Math.max(0, p2 - 1); continue; }
        if (c === "[" && p2 === 0) { bIdx = k; break; }
      }
      if (bIdx !== -1) {
        baseEnd = bIdx;
        var pos = bIdx;
        while (pos < rawStep.length) {
          if (rawStep.charAt(pos) !== "[") break;
          pos++;
          var predStart = pos;
          var depth = 1;
          var pq = "";
          while (pos < rawStep.length && depth > 0) {
            var pc = rawStep.charAt(pos);
            if (pq) { if (pc === pq) pq = ""; pos++; continue; }
            if (pc === '"' || pc === "'") { pq = pc; pos++; continue; }
            if (pc === "[") depth++;
            else if (pc === "]") depth--;
            if (depth > 0) pos++;
          }
          predicates.push(trim(rawStep.slice(predStart, pos)));
          if (pos < rawStep.length && rawStep.charAt(pos) === "]") pos++;
          while (pos < rawStep.length && /\\s/.test(rawStep.charAt(pos))) pos++;
        }
      }

      var nodeTest = trim(rawStep.slice(0, baseEnd));
      var axis = descendant ? "descendant" : "child";
      var axisMatch = nodeTest.match(/^([a-z-]+)::(.*)$/i);
      if (axisMatch) {
        axis = axisMatch[1].toLowerCase();
        nodeTest = trim(axisMatch[2]);
      } else if (nodeTest.charAt(0) === "@") {
        axis = "attribute";
        nodeTest = nodeTest.slice(1);
      } else if (nodeTest === "..") {
        axis = "parent";
        nodeTest = "*";
      } else if (nodeTest === ".") {
        axis = "self";
        nodeTest = "*";
      }

      steps.push({ axis: axis, nodeTest: nodeTest, predicates: predicates });
    }

    return { isAbsolute: isAbsolute, steps: steps };
  }

  function unquoteXPathString(expr) {
    var s = trim(expr);
    if ((s.charAt(0) === '"' && s.charAt(s.length - 1) === '"') ||
        (s.charAt(0) === "'" && s.charAt(s.length - 1) === "'")) {
      return s.slice(1, -1);
    }
    return null;
  }

  function splitXPathArgs(rawArgs) {
    return splitTopLevel(rawArgs, ",").map(trim);
  }

  function evalXPathValue(node, expr) {
    var s = trim(expr);
    var lit = unquoteXPathString(s);
    if (lit !== null) return lit;

    if (s === "." || s === "text()") {
      return node.textContent != null ? String(node.textContent) : "";
    }
    if (s.charAt(0) === "@") {
      if (node.nodeType !== 1) return "";
      var v = node.getAttribute(s.slice(1));
      return v === null ? "" : v;
    }
    var normMatch = s.match(/^normalize-space\\((.*)\\)$/i);
    if (normMatch) {
      var inner = trim(normMatch[1]);
      return trimInternal(inner ? evalXPathValue(node, inner) : (node.textContent || ""));
    }
    var concatMatch = s.match(/^concat\\((.*)\\)$/i);
    if (concatMatch) {
      return splitXPathArgs(concatMatch[1]).map(function(a) { return evalXPathValue(node, a); }).join("");
    }
    // Relative sub-path inside predicate (e.g. ./span or span)
    var subNodes = evalXPath(node, s);
    if (subNodes.length > 0) {
      return subNodes[0].nodeType === 2 ? subNodes[0].value : (subNodes[0].textContent || "");
    }
    return "";
  }

  function splitByKeyword(expr, keyword) {
    var parts = [];
    var cur = "";
    var quote = "";
    var paren = 0;
    var bracket = 0;
    var re = new RegExp("^\\\\s+" + keyword + "\\\\s+", "i");
    for (var i = 0; i < expr.length; i++) {
      var ch = expr.charAt(i);
      if (quote) { cur += ch; if (ch === quote) quote = ""; continue; }
      if (ch === '"' || ch === "'") { quote = ch; cur += ch; continue; }
      if (ch === "(") { paren++; cur += ch; continue; }
      if (ch === ")") { paren = Math.max(0, paren - 1); cur += ch; continue; }
      if (ch === "[") { bracket++; cur += ch; continue; }
      if (ch === "]") { bracket = Math.max(0, bracket - 1); cur += ch; continue; }
      if (paren === 0 && bracket === 0) {
        var m = re.exec(expr.slice(i));
        if (m) {
          parts.push(trim(cur));
          cur = "";
          i += m[0].length - 1;
          continue;
        }
      }
      cur += ch;
    }
    parts.push(trim(cur));
    return parts;
  }

  function evalXPathPredicate(node, pred, position1Based, totalCount) {
    var p = trim(pred);
    if (!p) return true;

    // Strip outer parens if they wrap the whole expression
    if (p.charAt(0) === "(" && p.charAt(p.length - 1) === ")") {
      var depth = 0;
      var q = "";
      var wraps = true;
      for (var k = 0; k < p.length - 1; k++) {
        var c = p.charAt(k);
        if (q) { if (c === q) q = ""; continue; }
        if (c === '"' || c === "'") { q = c; continue; }
        if (c === "(") depth++;
        else if (c === ")") depth--;
        if (depth === 0) { wraps = false; break; }
      }
      if (wraps) return evalXPathPredicate(node, p.slice(1, -1), position1Based, totalCount);
    }

    if (/^\\d+$/.test(p)) {
      return position1Based === parseInt(p, 10);
    }
    if (p === "last()") {
      return position1Based === totalCount;
    }

    var orParts = splitByKeyword(p, "or");
    if (orParts.length > 1) {
      for (var o = 0; o < orParts.length; o++) {
        if (evalXPathPredicate(node, orParts[o], position1Based, totalCount)) return true;
      }
      return false;
    }

    var andParts = splitByKeyword(p, "and");
    if (andParts.length > 1) {
      for (var a = 0; a < andParts.length; a++) {
        if (!evalXPathPredicate(node, andParts[a], position1Based, totalCount)) return false;
      }
      return true;
    }

    var notMatch = p.match(/^not\\((.*)\\)$/i);
    if (notMatch) {
      return !evalXPathPredicate(node, notMatch[1], position1Based, totalCount);
    }

    var containsMatch = p.match(/^contains\\((.*)\\)$/i);
    if (containsMatch) {
      var cArgs = splitXPathArgs(containsMatch[1]);
      if (cArgs.length >= 2) {
        return evalXPathValue(node, cArgs[0]).indexOf(evalXPathValue(node, cArgs[1])) !== -1;
      }
      return false;
    }

    var startsMatch = p.match(/^starts-with\\((.*)\\)$/i);
    if (startsMatch) {
      var sArgs = splitXPathArgs(startsMatch[1]);
      if (sArgs.length >= 2) {
        return evalXPathValue(node, sArgs[0]).indexOf(evalXPathValue(node, sArgs[1])) === 0;
      }
      return false;
    }

    // Comparison = or != outside quotes/parens
    var quote = "";
    var paren = 0;
    for (var i = 0; i < p.length; i++) {
      var ch = p.charAt(i);
      if (quote) { if (ch === quote) quote = ""; continue; }
      if (ch === '"' || ch === "'") { quote = ch; continue; }
      if (ch === "(") { paren++; continue; }
      if (ch === ")") { paren = Math.max(0, paren - 1); continue; }
      if (paren === 0) {
        if (ch === "!" && p.charAt(i + 1) === "=") {
          return evalXPathValue(node, p.slice(0, i)) !== evalXPathValue(node, p.slice(i + 2));
        }
        if (ch === "=") {
          return evalXPathValue(node, p.slice(0, i)) === evalXPathValue(node, p.slice(i + 1));
        }
      }
    }

    // Existence checks: @attr or sub-element
    if (p.charAt(0) === "@") {
      return node.nodeType === 1 && node.hasAttribute(p.slice(1));
    }
    return evalXPath(node, p).length > 0;
  }

  function matchNodeTest(node, nodeTest) {
    if (nodeTest === "node()") return true;
    if (nodeTest === "text()") return node.nodeType === 3;
    if (node.nodeType !== 1) return false;
    if (nodeTest === "*") return true;
    var colon = nodeTest.indexOf(":");
    var local = (colon >= 0 ? nodeTest.slice(colon + 1) : nodeTest).toLowerCase();
    return node._tag === local;
  }

  function evalSingleXPath(contextNode, expr) {
    var parsed = parseXPathSteps(expr);
    var root = parsed.isAbsolute ? (contextNode.ownerDocument || contextNode) : contextNode;
    var current = [root];

    for (var s = 0; s < parsed.steps.length; s++) {
      var step = parsed.steps[s];
      var next = [];

      for (var n = 0; n < current.length; n++) {
        var ctx = current[n];
        var candidates = [];

        if (step.axis === "attribute") {
          if (ctx.nodeType === 1) {
            if (step.nodeTest === "*") {
              candidates = ctx.attributes;
            } else {
              var attrVal = ctx.getAttribute(step.nodeTest);
              if (attrVal !== null) {
                candidates.push(new AttrNode(step.nodeTest.toLowerCase(), attrVal, ctx));
              }
            }
          }
        } else if (step.axis === "self") {
          if (matchNodeTest(ctx, step.nodeTest)) candidates.push(ctx);
        } else if (step.axis === "parent") {
          if (ctx.parentNode && matchNodeTest(ctx.parentNode, step.nodeTest)) {
            candidates.push(ctx.parentNode);
          }
        } else if (step.axis === "ancestor") {
          var anc = ctx.parentNode;
          while (anc) {
            if (matchNodeTest(anc, step.nodeTest)) candidates.push(anc);
            anc = anc.parentNode;
          }
        } else if (step.axis === "following-sibling") {
          var fs = ctx.nextElementSibling;
          while (fs) {
            if (matchNodeTest(fs, step.nodeTest)) candidates.push(fs);
            fs = fs.nextElementSibling;
          }
        } else if (step.axis === "preceding-sibling") {
          var ps = ctx.previousElementSibling;
          while (ps) {
            if (matchNodeTest(ps, step.nodeTest)) candidates.push(ps);
            ps = ps.previousElementSibling;
          }
        } else if (step.axis === "child") {
          var kids = step.nodeTest === "text()" || step.nodeTest === "node()"
            ? (ctx.childNodes || [])
            : (ctx.children || []);
          for (var c = 0; c < kids.length; c++) {
            if (matchNodeTest(kids[c], step.nodeTest)) candidates.push(kids[c]);
          }
        } else if (step.axis === "descendant") {
          if (step.nodeTest === "text()" || step.nodeTest === "node()") {
            (function walkAll(parent) {
              var ch = parent.childNodes || [];
              for (var k = 0; k < ch.length; k++) {
                if (matchNodeTest(ch[k], step.nodeTest)) candidates.push(ch[k]);
                if (ch[k].childNodes) walkAll(ch[k]);
              }
            })(ctx);
          } else {
            walkElements(ctx, function(el) {
              if (matchNodeTest(el, step.nodeTest)) candidates.push(el);
            });
          }
        }

        // Apply predicates sequentially
        var filtered = candidates;
        for (var p = 0; p < step.predicates.length; p++) {
          var pred = step.predicates[p];
          var passed = [];
          for (var f = 0; f < filtered.length; f++) {
            if (evalXPathPredicate(filtered[f], pred, f + 1, filtered.length)) {
              passed.push(filtered[f]);
            }
          }
          filtered = passed;
        }

        for (var r = 0; r < filtered.length; r++) {
          if (next.indexOf(filtered[r]) === -1) next.push(filtered[r]);
        }
      }

      current = next;
      if (current.length === 0) break;
    }

    return current;
  }

  function evalXPath(contextNode, xpathExpr) {
    if (!contextNode || !xpathExpr) return [];
    var unions = splitTopLevel(String(xpathExpr), "|");
    var out = [];
    for (var i = 0; i < unions.length; i++) {
      var part = trim(unions[i]);
      if (!part) continue;
      var found = evalSingleXPath(contextNode, part);
      for (var j = 0; j < found.length; j++) {
        if (out.indexOf(found[j]) === -1) out.push(found[j]);
      }
    }
    return out;
  }

  function xpath(doc, xpathExpr) {
    return evalXPath(doc || __doc, xpathExpr);
  }

  function xpathText(doc, xpathExpr, _nsResolver, delimiter) {
    var nodes = evalXPath(doc || __doc, xpathExpr);
    if (nodes.length === 0) return null;
    var sep = (delimiter !== undefined && delimiter !== null) ? String(delimiter) : ", ";
    var parts = [];
    for (var i = 0; i < nodes.length; i++) {
      var n = nodes[i];
      parts.push(n.nodeType === 2 ? String(n.value) : String(n.textContent || ""));
    }
    return parts.join(sep);
  }

  // ---- Document Hydration ----

  function hydrateAst(ast, locationObj, fallbackTitle) {
    var doc = {
      nodeType: 9,
      nodeName: "#document",
      URL: locationObj.href,
      documentURI: locationObj.href,
      location: locationObj,
      childNodes: [],
      children: [],
      documentElement: null,
      head: null,
      body: null,
      title: fallbackTitle || ""
    };

    var idMap = Object.create(null);

    function build(node, parent) {
      if (typeof node === "string") {
        var tn = new TextNode(node, parent);
        parent.childNodes.push(tn);
        return;
      }
      var el = new ElementNode(node.t, node.a, parent, doc);
      parent.childNodes.push(el);
      parent.children.push(el);

      var idVal = el.getAttribute("id");
      if (idVal && !idMap[idVal]) idMap[idVal] = el;
      if (el._tag === "html" && !doc.documentElement) doc.documentElement = el;
      if (el._tag === "head" && !doc.head) doc.head = el;
      if (el._tag === "body" && !doc.body) doc.body = el;

      if (node.c) {
        for (var i = 0; i < node.c.length; i++) {
          build(node.c[i], el);
        }
      }
    }

    if (ast && ast.c) {
      for (var i = 0; i < ast.c.length; i++) {
        build(ast.c[i], doc);
      }
    }

    var titleEls = findByTagName(doc, "title");
    if (titleEls.length > 0) {
      var t = trimInternal(titleEls[0].textContent);
      if (t) doc.title = t;
    }

    doc.getElementById = function(id) {
      return idMap[String(id)] || null;
    };
    doc.getElementsByTagName = function(tag) {
      return findByTagName(doc, tag);
    };
    doc.getElementsByClassName = function(classes) {
      return findByClassName(doc, classes);
    };
    doc.querySelector = function(sel) {
      var all = queryAll(doc, sel, true);
      return all.length > 0 ? all[0] : null;
    };
    doc.querySelectorAll = function(sel) {
      return queryAll(doc, sel, false);
    };
    doc.evaluate = function(expr, contextNode) {
      var list = evalXPath(contextNode || doc, expr);
      var idx = 0;
      return {
        iterateNext: function() { return idx < list.length ? list[idx++] : null; },
        snapshotLength: list.length,
        snapshotItem: function(n) { return list[n] || null; },
        singleNodeValue: list[0] || null,
        stringValue: list[0] ? (list[0].nodeType === 2 ? list[0].value : list[0].textContent) : ""
      };
    };

    return doc;
  }

  // ---- Zotero & ZU Globals ----

  function clonePlainValue(val, depth) {
    if (depth > 8) return undefined;
    if (val === null || val === undefined) return val;
    var t = typeof val;
    if (t === "string" || t === "number" || t === "boolean") return val;
    if (t === "function") return undefined;
    if (Array.isArray(val)) {
      var arr = [];
      for (var i = 0; i < val.length; i++) {
        var cloned = clonePlainValue(val[i], depth + 1);
        if (cloned !== undefined) arr.push(cloned);
      }
      return arr;
    }
    if (t === "object") {
      var obj = {};
      var keys = Object.keys(val);
      for (var k = 0; k < keys.length; k++) {
        var key = keys[k];
        if (key === "complete" || key === "seeAlso" && Array.isArray(val[key]) && val[key].length === 0) {
          if (key === "complete") continue;
        }
        var v = clonePlainValue(val[key], depth + 1);
        if (v !== undefined) obj[key] = v;
      }
      return obj;
    }
    return undefined;
  }

  function ZoteroItem(itemType) {
    this.itemType = itemType || "webpage";
    this.title = "";
    this.creators = [];
    this.tags = [];
    this.notes = [];
    this.attachments = [];
  }

  ZoteroItem.prototype.complete = function() {
    var snapshot = clonePlainValue(this, 0);
    if (snapshot && typeof snapshot === "object") {
      __collectedItems.push(snapshot);
    }
  };

  var ZU = {
    trim: trim,
    trimInternal: trimInternal,
    cleanAuthor: cleanAuthor,
    strToISO: strToISO,
    unescapeHTML: unescapeHTML,
    superCleanString: superCleanString,
    cleanDOI: cleanDOI,
    cleanISBN: cleanISBN,
    cleanISSN: cleanISSN,
    cleanTags: cleanTags,
    xpath: xpath,
    xpathText: xpathText
  };

  global.Zotero = {
    Item: ZoteroItem,
    Utilities: ZU,
    debug: function() {
      if (__debugLog.length < 50) {
        var parts = [];
        for (var i = 0; i < arguments.length; i++) parts.push(String(arguments[i]));
        __debugLog.push(parts.join(" "));
      }
    }
  };
  global.ZU = ZU;

  // Common Zotero web translator scaffold helpers
  global.attr = function(docOrEl, selector, attrName) {
    var target = (docOrEl && docOrEl.querySelector) ? docOrEl.querySelector(selector) : null;
    if (!target) return null;
    return target.getAttribute(attrName);
  };
  global.text = function(docOrEl, selector) {
    var target = (docOrEl && docOrEl.querySelector) ? docOrEl.querySelector(selector) : null;
    if (!target) return "";
    return trimInternal(target.textContent);
  };

  global.__zincInit = function(payloadJson) {
    var payload = JSON.parse(payloadJson);
    __url = payload.url || "";
    __doc = hydrateAst(payload.ast, payload.location, payload.title || "");
  };

  global.__zincExecuteTranslator = function() {
    if (typeof global.detectWeb !== "function") {
      return JSON.stringify({
        ok: false,
        error: "Translator does not define detectWeb()",
        detectedType: null,
        items: []
      });
    }
    var detected = global.detectWeb(__doc, __url);
    if (!detected) {
      return JSON.stringify({
        ok: true,
        detectedType: null,
        items: []
      });
    }
    var detectedType = typeof detected === "string" ? detected : String(detected);
    if (typeof global.doWeb === "function") {
      global.doWeb(__doc, __url);
    }
    return JSON.stringify({
      ok: true,
      detectedType: detectedType,
      items: __collectedItems
    });
  };

  global.__zincReadCollectedItems = function() {
    return JSON.stringify(__collectedItems);
  };
})(globalThis);
`;

// ---------------------------------------------------------------------------
// Execution Engine
// ---------------------------------------------------------------------------

function formatQuickJsError(
	dumped: unknown,
	timedOut: boolean,
	timeoutMs: number,
): string {
	if (timedOut) {
		return `Translator execution timed out after ${timeoutMs}ms`;
	}
	if (typeof dumped === "string") {
		if (/interrupted/i.test(dumped)) {
			return `Translator execution timed out after ${timeoutMs}ms`;
		}
		return dumped;
	}
	if (dumped && typeof dumped === "object") {
		const rec = dumped as { name?: unknown; message?: unknown };
		const name = typeof rec.name === "string" ? rec.name : "";
		const message = typeof rec.message === "string" ? rec.message : "";
		if (/interrupted/i.test(message)) {
			return `Translator execution timed out after ${timeoutMs}ms`;
		}
		if (name && message) return `${name}: ${message}`;
		if (message) return message;
	}
	return "Translator execution failed in QuickJS sandbox";
}

/**
 * Execute a downloaded Zotero `.js` translator inside an isolated, resource-limited
 * QuickJS-WASM sandbox. Lazily instantiates QuickJS-WASM on first invocation.
 */
export async function runTranslatorInQuickJs(
	context: TranslatorExecutionContext,
	opts: QuickJsTranslatorOptions = {},
): Promise<TranslatorExecutionResult> {
	const translatorId = context.translator.header.translatorID;
	const translatorLabel = context.translator.header.label;
	const memoryLimitBytes = opts.memoryLimitBytes ?? DEFAULT_QUICKJS_MEMORY_LIMIT_BYTES;
	const maxStackSizeBytes = opts.maxStackSizeBytes ?? DEFAULT_QUICKJS_MAX_STACK_BYTES;
	const timeoutMs = opts.timeoutMs ?? DEFAULT_QUICKJS_TIMEOUT_MS;

	let quickjs: QuickJSWASMModule;
	try {
		quickjs = await loadQuickJsModule(opts);
	} catch (err) {
		return {
			ok: false,
			items: [],
			detectedType: null,
			translatorId,
			translatorLabel,
			error: `Failed to load QuickJS-WASM runtime: ${err instanceof Error ? err.message : String(err)}`,
		};
	}

	const ast = parseHtmlToAst(context.html ?? "");
	const payloadJson = JSON.stringify({
		url: context.url,
		title: context.title,
		location: buildLocationObject(context.url),
		ast,
	});
	const translatorBody = stripTranslatorHeader(context.translator.source);

	const runtime = quickjs.newRuntime();
	runtime.setMemoryLimit(memoryLimitBytes);
	runtime.setMaxStackSize(maxStackSizeBytes);

	const deadline = Date.now() + timeoutMs;
	let timedOut = false;
	runtime.setInterruptHandler(() => {
		if (Date.now() > deadline) {
			timedOut = true;
			return true;
		}
		return false;
	});

	const vm = runtime.newContext();
	const trackedHandles: QuickJSHandle[] = [];
	const track = <T extends QuickJSHandle>(h: T): T => {
		trackedHandles.push(h);
		return h;
	};

	try {
		// 1. Bootstrap clean-room Zotero / DOM / ZU runtime shim
		const shimRes = vm.evalCode(QUICKJS_ZOTERO_SHIM_JS, "zinc-zotero-shim.js");
		if (shimRes.error) {
			const dumped = vm.dump(shimRes.error);
			shimRes.error.dispose();
			return {
				ok: false,
				items: [],
				detectedType: null,
				translatorId,
				translatorLabel,
				error: formatQuickJsError(dumped, timedOut, timeoutMs),
			};
		}
		shimRes.value.dispose();

		// 2. Hydrate parsed HTML document & URL inside QuickJS
		const initFn = track(vm.getProp(vm.global, "__zincInit"));
		const payloadHandle = track(vm.newString(payloadJson));
		const initCall = vm.callFunction(initFn, vm.global, payloadHandle);
		if (initCall.error) {
			const dumped = vm.dump(initCall.error);
			initCall.error.dispose();
			return {
				ok: false,
				items: [],
				detectedType: null,
				translatorId,
				translatorLabel,
				error: formatQuickJsError(dumped, timedOut, timeoutMs),
			};
		}
		initCall.value.dispose();

		// 3. Evaluate stripped Zotero translator body
		const bodyRes = vm.evalCode(
			translatorBody,
			context.translator.path || `${translatorLabel}.js`,
		);
		if (bodyRes.error) {
			const dumped = vm.dump(bodyRes.error);
			bodyRes.error.dispose();
			return {
				ok: false,
				items: [],
				detectedType: null,
				translatorId,
				translatorLabel,
				error: formatQuickJsError(dumped, timedOut, timeoutMs),
			};
		}
		bodyRes.value.dispose();

		// 4. Run detectWeb(doc, url) and, if truthy, doWeb(doc, url)
		const execFn = track(vm.getProp(vm.global, "__zincExecuteTranslator"));
		const execCall = vm.callFunction(execFn, vm.global);
		if (execCall.error) {
			const dumped = vm.dump(execCall.error);
			execCall.error.dispose();
			return {
				ok: false,
				items: [],
				detectedType: null,
				translatorId,
				translatorLabel,
				error: formatQuickJsError(dumped, timedOut, timeoutMs),
			};
		}
		const execJson = vm.getString(execCall.value);
		execCall.value.dispose();

		// Drain any pending Promise microtasks scheduled by async doWeb() translators
		let jobPass = 0;
		while (jobPass < MAX_PENDING_JOB_PASSES) {
			const pending = runtime.executePendingJobs(16);
			if (pending.error) {
				const dumped = vm.dump(pending.error);
				pending.error.dispose();
				return {
					ok: false,
					items: [],
					detectedType: null,
					translatorId,
					translatorLabel,
					error: formatQuickJsError(dumped, timedOut, timeoutMs),
				};
			}
			if (pending.value === 0) break;
			jobPass++;
		}

		const parsed = JSON.parse(execJson) as {
			ok: boolean;
			detectedType?: string | null;
			items?: Array<Record<string, unknown>>;
			error?: string;
		};

		let items = Array.isArray(parsed.items) ? parsed.items : [];
		if (jobPass > 0 && parsed.ok && parsed.detectedType) {
			const readFn = track(vm.getProp(vm.global, "__zincReadCollectedItems"));
			const readCall = vm.callFunction(readFn, vm.global);
			if (!readCall.error) {
				const updatedItems = JSON.parse(vm.getString(readCall.value)) as unknown;
				readCall.value.dispose();
				if (Array.isArray(updatedItems)) {
					items = updatedItems as Array<Record<string, unknown>>;
				}
			} else {
				readCall.error.dispose();
			}
		}

		if (!parsed.ok) {
			return {
				ok: false,
				items: [],
				detectedType: parsed.detectedType ?? null,
				translatorId,
				translatorLabel,
				error: parsed.error || "Translator execution failed",
			};
		}

		return {
			ok: true,
			items,
			detectedType: parsed.detectedType ?? null,
			translatorId,
			translatorLabel,
		};
	} catch (err) {
		return {
			ok: false,
			items: [],
			detectedType: null,
			translatorId,
			translatorLabel,
			error: timedOut
				? `Translator execution timed out after ${timeoutMs}ms`
				: err instanceof Error
					? err.message
					: String(err),
		};
	} finally {
		for (let i = trackedHandles.length - 1; i >= 0; i--) {
			const handle = trackedHandles[i];
			if (handle && handle.alive) {
				handle.dispose();
			}
		}
		vm.dispose();
		runtime.removeInterruptHandler();
		runtime.dispose();
	}
}

/**
 * Create a reusable `TranslatorJsRunner` bound to optional QuickJS resource limits
 * or WASM location overrides.
 */
export function createQuickJsTranslatorRunner(
	opts: QuickJsTranslatorOptions = {},
): TranslatorJsRunner {
	return async (context: TranslatorExecutionContext) =>
		await runTranslatorInQuickJs(context, opts);
}
