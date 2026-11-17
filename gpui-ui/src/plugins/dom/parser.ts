// A small, safe markup parser for innerHTML, DOMParser, MozXULElement.parseXULToFragment and pref-pane .xhtml files. It only builds
// nodes (never runs scripts, never fetches). "html" is forgiving (implied end tags, void elements); "xhtml" is XML-shaped (self-closing
// tags, case-sensitive, xmlns / html: / xul: prefixes), as Firefox parses innerHTML in an XHTML document.
import { HTML_NS, XUL_NS, type PluginDocument, type PluginNode } from "../contract";
import type { DocumentImpl, ElementImpl } from "./nodes";

const VOID = new Set(["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"]);
const RAW = new Set(["script", "style", "textarea", "title"]);
const P_CLOSERS = new Set([
	"address",
	"article",
	"aside",
	"blockquote",
	"div",
	"dl",
	"fieldset",
	"footer",
	"form",
	"h1",
	"h2",
	"h3",
	"h4",
	"h5",
	"h6",
	"header",
	"hr",
	"main",
	"nav",
	"ol",
	"p",
	"pre",
	"section",
	"table",
	"ul",
]);

/** Tags that are XUL when the markup has no namespace (what MozXULElement.parseXULToFragment assumes). */
export const XUL_TAGS = new Set([
	"vbox",
	"hbox",
	"box",
	"stack",
	"deck",
	"grid",
	"row",
	"column",
	"columns",
	"rows",
	"scrollbox",
	"splitter",
	"spacer",
	"separator",
	"description",
	"toolbarbutton",
	"toolbar",
	"toolbox",
	"toolbarspring",
	"toolbarseparator",
	"menulist",
	"menupopup",
	"menuitem",
	"menu",
	"menubar",
	"menuseparator",
	"popupset",
	"panel",
	"tooltip",
	"checkbox",
	"radio",
	"radiogroup",
	"tabbox",
	"tabs",
	"tab",
	"tabpanels",
	"tabpanel",
	"richlistbox",
	"richlistitem",
	"editable-text",
	"progressmeter",
	"groupbox",
	"caption",
	"keyset",
	"key",
	"command",
	"commandset",
	"broadcaster",
	"browser",
	"tree",
	"treechildren",
	"treecols",
	"treecol",
	"treeitem",
	"treerow",
	"treecell",
	"image",
	"label",
	"button",
	"textbox",
]);

const ENTITIES: Record<string, string> = {
	amp: "&",
	lt: "<",
	gt: ">",
	quot: '"',
	apos: "'",
	nbsp: " ",
	copy: "©",
	hellip: "…",
	ndash: "–",
	mdash: "—",
	laquo: "«",
	raquo: "»",
};
export function decodeEntities(s: string): string {
	if (!s.includes("&")) return s;
	return s.replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (m, e: string) => {
		if (e[0] === "#") {
			const code = e[1] === "x" || e[1] === "X" ? parseInt(e.slice(2), 16) : parseInt(e.slice(1), 10);
			return code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : m;
		}
		return ENTITIES[e.toLowerCase()] ?? m;
	});
}

interface Frame {
	node: PluginNode;
	local: string;
	defaultNs: string | null;
	prefixes: Record<string, string>;
}

const ATTR = /([^\s"'<>/=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/y;

/** `forceXul`: treat un-namespaced XUL tag names as XUL in any document (MozXULElement.parseXULToFragment). */
export function parseMarkup(docIn: PluginDocument, src: string, kind: "html" | "xhtml", forceXul = false): PluginNode {
	const doc = docIn as unknown as DocumentImpl;
	const xml = kind === "xhtml";
	const root = doc.createDocumentFragment();
	const stack: Frame[] = [{ node: root, local: "#root", defaultNs: null, prefixes: { html: HTML_NS, xul: XUL_NS } }];
	const l10n: ElementImpl[] = [];
	const top = () => stack[stack.length - 1];
	const text = (t: string) => {
		if (t) top().node.appendChild(doc.createTextNode(t));
	};
	const same = (a: string, b: string) => (xml ? a === b : a.toLowerCase() === b.toLowerCase());
	let i = 0;
	while (i < src.length) {
		const lt = src.indexOf("<", i);
		if (lt < 0) {
			text(decodeEntities(src.slice(i)));
			break;
		}
		if (lt > i) text(decodeEntities(src.slice(i, lt)));
		i = lt;
		if (src.startsWith("<!--", i)) {
			const end = src.indexOf("-->", i + 4);
			const body = src.slice(i + 4, end < 0 ? src.length : end);
			top().node.appendChild(doc.createComment(body));
			i = end < 0 ? src.length : end + 3;
			continue;
		}
		if (src.startsWith("<![CDATA[", i)) {
			const end = src.indexOf("]]>", i);
			text(src.slice(i + 9, end < 0 ? src.length : end));
			i = end < 0 ? src.length : end + 3;
			continue;
		}
		if (src[i + 1] === "!" || src[i + 1] === "?") {
			const end = src.indexOf(">", i);
			i = end < 0 ? src.length : end + 1;
			continue;
		}
		if (src[i + 1] === "/") {
			const end = src.indexOf(">", i);
			const name = src.slice(i + 2, end < 0 ? src.length : end).trim();
			i = end < 0 ? src.length : end + 1;
			const local = name.includes(":") ? name.slice(name.indexOf(":") + 1) : name;
			for (let k = stack.length - 1; k >= 1; k--) {
				if (same(stack[k].local, local)) {
					stack.length = k;
					break;
				}
			}
			continue;
		}
		const m = /^<([A-Za-z][^\s/>]*)/.exec(src.slice(i, i + 200));
		if (!m) {
			text("<");
			i++;
			continue;
		}
		const rawName = m[1];
		i += m[0].length;
		const attrs: [string, string][] = [];
		let selfClose = false;
		for (;;) {
			while (i < src.length && /\s/.test(src[i])) i++;
			if (i >= src.length) break;
			if (src[i] === ">") {
				i++;
				break;
			}
			if (src[i] === "/" && src[i + 1] === ">") {
				selfClose = true;
				i += 2;
				break;
			}
			if (src[i] === "/") {
				i++;
				continue;
			}
			ATTR.lastIndex = i;
			const am = ATTR.exec(src);
			if (!am) {
				i++;
				continue;
			}
			i = ATTR.lastIndex;
			attrs.push([am[1], decodeEntities(am[2] ?? am[3] ?? am[4] ?? "")]);
		}
		const colon = rawName.indexOf(":");
		const prefix = colon >= 0 ? rawName.slice(0, colon) : "";
		const local = xml ? (colon >= 0 ? rawName.slice(colon + 1) : rawName) : rawName.toLowerCase();
		if (!xml) {
			// implied end tags
			const t = top().local;
			if (P_CLOSERS.has(local) && t === "p") stack.pop();
			else if (local === "li" && t === "li") stack.pop();
			else if ((local === "dt" || local === "dd") && (t === "dt" || t === "dd")) stack.pop();
			else if ((local === "td" || local === "th") && (t === "td" || t === "th")) stack.pop();
			else if (local === "tr" && (t === "tr" || t === "td" || t === "th")) {
				while (top().local !== "table" && top().local !== "tbody" && top().local !== "thead" && stack.length > 1) stack.pop();
			} else if (local === "option" && t === "option") stack.pop();
		}
		const parent = top();
		let defaultNs = parent.defaultNs;
		const prefixes = { ...parent.prefixes };
		for (const [n, v] of attrs) {
			if (n === "xmlns") defaultNs = v;
			else if (n.startsWith("xmlns:")) prefixes[n.slice(6)] = v;
		}
		let ns: string | null = HTML_NS;
		if (xml) {
			if (prefix) ns = prefixes[prefix] ?? HTML_NS;
			else if (defaultNs) ns = defaultNs;
			else ns = (doc.kind === "xul" || forceXul) && XUL_TAGS.has(local) ? XUL_NS : HTML_NS;
		}
		const el = doc.createElementNS(ns, local) as ElementImpl;
		for (const [n, v] of attrs) {
			if (n === "xmlns" || n.startsWith("xmlns:")) continue;
			const name = n.includes(":") && xml ? n.slice(n.indexOf(":") + 1) : n;
			// data-l10n-* are set without triggering a translation: children are not parsed yet (translated once the tree is built)
			if (name === "data-l10n-id" || name === "data-l10n-args") el._attrs.set(name, v);
			else el.setAttribute(name, v);
		}
		if (el.hasAttribute("data-l10n-id")) l10n.push(el);
		parent.node.appendChild(el);
		const isVoid = !xml && VOID.has(local);
		if (selfClose || isVoid) {
			if (!isVoid && !xml) {
				// `<div/>` in HTML is an open tag; keep it open like browsers do
				stack.push({ node: el, local, defaultNs, prefixes });
			}
			continue;
		}
		if ((RAW.has(local) && !xml) || (xml && (local === "style" || local === "script"))) {
			// the closing tag may carry a namespace prefix (`</html:style>` in XHTML panes); without it the rest of the file was swallowed
			const close = new RegExp(`</(?:[\\w.-]+:)?${local}\\s*>`, "i").exec(src.slice(i));
			const end = close ? i + close.index : src.length;
			const body = src.slice(i, end);
			if (body) el.appendChild(doc.createTextNode(local === "textarea" || local === "title" ? decodeEntities(body) : body));
			i = close ? end + close[0].length : src.length;
			continue;
		}
		stack.push({ node: el, local, defaultNs, prefixes });
	}
	for (const el of l10n) {
		el._l10nDone = false;
		doc._translate(el);
	}
	return root;
}
