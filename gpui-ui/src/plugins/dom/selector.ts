// A small CSS selector engine for querySelector/matches and the stylesheet subset: type, *, #id, .class, [attr op value], the
// pseudo-classes :not() :first-child :last-child :only-child :nth-child(n|odd|even|an+b) :empty :scope :checked :disabled
// :hover(never matches), and the combinators " " > + ~ with comma lists. Anything else makes the selector match nothing
// (callers never see a throw from a selector a plugin wrote for real Firefox).

/** What the engine needs from an element (implemented by dom/nodes.ts). */
export interface SelNode {
	readonly nodeType: number;
	readonly localName: string;
	readonly parentNode: SelNode | null;
	readonly childNodes: SelNode[];
	id: string;
	getAttribute(name: string): string | null;
	hasAttribute(name: string): boolean;
	readonly classList: { contains(c: string): boolean };
}

interface AttrTest {
	name: string;
	op: "" | "=" | "~=" | "|=" | "^=" | "$=" | "*=";
	value: string;
	ci: boolean;
}
interface Compound {
	tag: string | null; // lower-case local name, null = any
	id: string | null;
	classes: string[];
	attrs: AttrTest[];
	pseudos: { name: string; arg?: string; not?: Complex[] }[];
}
/** compounds[0] is the leftmost; combs[i] joins compounds[i] and compounds[i+1]. */
interface Complex {
	compounds: Compound[];
	combs: (" " | ">" | "+" | "~")[];
}

const cache = new Map<string, Complex[] | null>();

const IDENT = /^(?:[\w-]|[^\x00-\x7f]|\\.)+/;
const unescape = (s: string) => s.replace(/\\(.)/g, "$1");

function parseCompound(src: string, pos: number): { c: Compound; pos: number } | null {
	const c: Compound = { tag: null, id: null, classes: [], attrs: [], pseudos: [] };
	let i = pos;
	let any = false;
	if (src[i] === "*") {
		i++;
		any = true;
	} else {
		const m = IDENT.exec(src.slice(i));
		if (m) {
			// `ns|tag` and `html:tag` selectors: keep the local part
			c.tag = unescape(m[0]).toLowerCase();
			i += m[0].length;
			any = true;
			if (src[i] === "|" && src[i + 1] !== "=") {
				const m2 = IDENT.exec(src.slice(i + 1)) ?? (src[i + 1] === "*" ? ["*"] : null);
				if (!m2) return null;
				c.tag = m2[0] === "*" ? null : unescape(m2[0]).toLowerCase();
				i += 1 + m2[0].length;
			}
		}
	}
	for (;;) {
		const ch = src[i];
		if (ch === "#" || ch === ".") {
			const m = IDENT.exec(src.slice(i + 1));
			if (!m) return null;
			if (ch === "#") c.id = unescape(m[0]);
			else c.classes.push(unescape(m[0]));
			i += 1 + m[0].length;
			any = true;
		} else if (ch === "[") {
			const end = findClose(src, i, "[", "]");
			if (end < 0) return null;
			const m = /^\s*([\w:.-]+)\s*(?:([~|^$*]?=)\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|([^\s\]]+))\s*(i|s)?)?\s*$/.exec(
				src.slice(i + 1, end),
			);
			if (!m) return null;
			c.attrs.push({
				name: m[1],
				op: (m[2] as AttrTest["op"]) ?? "",
				value: unescape(m[3] ?? m[4] ?? m[5] ?? ""),
				ci: m[6] === "i",
			});
			i = end + 1;
			any = true;
		} else if (ch === ":") {
			if (src[i + 1] === ":") return null; // pseudo-elements never match an element
			const m = /^:([\w-]+)/.exec(src.slice(i));
			if (!m) return null;
			i += m[0].length;
			const name = m[1].toLowerCase();
			let arg: string | undefined;
			if (src[i] === "(") {
				const end = findClose(src, i, "(", ")");
				if (end < 0) return null;
				arg = src.slice(i + 1, end).trim();
				i = end + 1;
			}
			if (name === "not" || name === "is" || name === "where") {
				const inner = parseList(arg ?? "");
				if (!inner) return null;
				c.pseudos.push({ name: name === "not" ? "not" : "is", not: inner });
			} else c.pseudos.push({ name, arg });
			any = true;
		} else break;
	}
	return any ? { c, pos: i } : null;
}

function findClose(s: string, open: number, o: string, c: string): number {
	let depth = 0;
	let quote = "";
	for (let i = open; i < s.length; i++) {
		const ch = s[i];
		if (quote) {
			if (ch === "\\") i++;
			else if (ch === quote) quote = "";
		} else if (ch === '"' || ch === "'") quote = ch;
		else if (ch === o) depth++;
		else if (ch === c && --depth === 0) return i;
	}
	return -1;
}

function parseComplex(src: string): Complex | null {
	const out: Complex = { compounds: [], combs: [] };
	let i = 0;
	const ws = () => {
		const s = i;
		while (i < src.length && /\s/.test(src[i])) i++;
		return i > s;
	};
	ws();
	for (;;) {
		const r = parseCompound(src, i);
		if (!r) return null;
		out.compounds.push(r.c);
		i = r.pos;
		const hadWs = ws();
		if (i >= src.length) break;
		const ch = src[i];
		if (ch === ">" || ch === "+" || ch === "~") {
			out.combs.push(ch);
			i++;
			ws();
		} else if (hadWs) out.combs.push(" ");
		else return null;
	}
	return out;
}

/** Split on top-level commas. */
function splitList(src: string): string[] {
	const parts: string[] = [];
	let depth = 0;
	let quote = "";
	let start = 0;
	for (let i = 0; i < src.length; i++) {
		const ch = src[i];
		if (quote) {
			if (ch === "\\") i++;
			else if (ch === quote) quote = "";
		} else if (ch === '"' || ch === "'") quote = ch;
		else if (ch === "(" || ch === "[") depth++;
		else if (ch === ")" || ch === "]") depth--;
		else if (ch === "," && depth === 0) {
			parts.push(src.slice(start, i));
			start = i + 1;
		}
	}
	parts.push(src.slice(start));
	return parts;
}

function parseList(src: string): Complex[] | null {
	const out: Complex[] = [];
	for (const p of splitList(src)) {
		const c = parseComplex(p.trim());
		if (!c) return null;
		out.push(c);
	}
	return out;
}

export function compileSelector(src: string): Complex[] | null {
	let r = cache.get(src);
	if (r === undefined) {
		r = parseList(src);
		if (cache.size > 500) cache.clear();
		cache.set(src, r);
	}
	return r;
}

const elementSiblings = (n: SelNode): SelNode[] => (n.parentNode ? n.parentNode.childNodes.filter((c) => c.nodeType === 1) : [n]);

function nth(arg: string | undefined, index: number): boolean {
	const a = (arg ?? "").replace(/\s+/g, "").toLowerCase();
	if (a === "odd") return index % 2 === 1;
	if (a === "even") return index % 2 === 0;
	const m = /^([+-]?\d*)n([+-]\d+)?$/.exec(a);
	if (m) {
		const step = m[1] === "" || m[1] === "+" ? 1 : m[1] === "-" ? -1 : +m[1];
		const off = m[2] ? +m[2] : 0;
		if (step === 0) return index === off;
		const k = (index - off) / step;
		return Number.isInteger(k) && k >= 0;
	}
	return /^[+-]?\d+$/.test(a) && index === +a;
}

function matchCompound(el: SelNode, c: Compound, scope: SelNode | null): boolean {
	if (el.nodeType !== 1) return false;
	if (c.tag && el.localName.toLowerCase() !== c.tag) return false;
	if (c.id !== null && el.id !== c.id) return false;
	for (const k of c.classes) if (!el.classList.contains(k)) return false;
	for (const t of c.attrs) {
		const v = el.getAttribute(t.name);
		if (v === null) return false;
		if (t.op === "") continue;
		const a = t.ci ? v.toLowerCase() : v;
		const b = t.ci ? t.value.toLowerCase() : t.value;
		switch (t.op) {
			case "=":
				if (a !== b) return false;
				break;
			case "~=":
				if (!a.split(/\s+/).includes(b)) return false;
				break;
			case "|=":
				if (a !== b && !a.startsWith(b + "-")) return false;
				break;
			case "^=":
				if (!b || !a.startsWith(b)) return false;
				break;
			case "$=":
				if (!b || !a.endsWith(b)) return false;
				break;
			case "*=":
				if (!b || !a.includes(b)) return false;
				break;
		}
	}
	for (const p of c.pseudos) {
		switch (p.name) {
			case "not":
				if (p.not!.some((cx) => matchComplex(el, cx, scope))) return false;
				break;
			case "is":
				if (!p.not!.some((cx) => matchComplex(el, cx, scope))) return false;
				break;
			case "first-child":
				if (elementSiblings(el)[0] !== el) return false;
				break;
			case "last-child": {
				const s = elementSiblings(el);
				if (s[s.length - 1] !== el) return false;
				break;
			}
			case "only-child":
				if (elementSiblings(el).length !== 1) return false;
				break;
			case "nth-child":
				if (!nth(p.arg, elementSiblings(el).indexOf(el) + 1)) return false;
				break;
			case "empty":
				if (
					el.childNodes.some(
						(n) => n.nodeType === 1 || (n.nodeType === 3 && ((n as unknown as { data: string }).data ?? "") !== ""),
					)
				)
					return false;
				break;
			case "scope":
				if (scope ? el !== scope : el.parentNode?.nodeType === 1) return false;
				break;
			case "checked":
				if (el.getAttribute("checked") === null || el.getAttribute("checked") === "false") return false;
				break;
			case "disabled":
				if (el.getAttribute("disabled") === null || el.getAttribute("disabled") === "false") return false;
				break;
			case "enabled":
				if (el.getAttribute("disabled") !== null && el.getAttribute("disabled") !== "false") return false;
				break;
			case "root":
				if (!el.parentNode || el.parentNode.nodeType !== 9) return false;
				break;
			default: // :hover :focus :active :focus-visible and unknown ones: no static match
				return false;
		}
	}
	return true;
}

function matchComplex(el: SelNode, cx: Complex, scope: SelNode | null): boolean {
	const go = (node: SelNode, idx: number): boolean => {
		if (!matchCompound(node, cx.compounds[idx], scope)) return false;
		if (idx === 0) return true;
		const comb = cx.combs[idx - 1];
		if (comb === ">") return node.parentNode?.nodeType === 1 && go(node.parentNode, idx - 1);
		if (comb === " ") {
			for (let p = node.parentNode; p && p.nodeType === 1; p = p.parentNode) if (go(p, idx - 1)) return true;
			return false;
		}
		const sib = elementSiblings(node);
		const at = sib.indexOf(node);
		if (comb === "+") return at > 0 && go(sib[at - 1], idx - 1);
		for (let k = at - 1; k >= 0; k--) if (go(sib[k], idx - 1)) return true;
		return false;
	};
	return go(el, cx.compounds.length - 1);
}

/** Does `el` match the selector list? Unparseable selectors match nothing. */
export function matches(el: SelNode, selector: string, scope: SelNode | null = null): boolean {
	const list = compileSelector(selector);
	return !!list && list.some((cx) => matchComplex(el, cx, scope));
}

/** Highest specificity (ids, classes+attrs+pseudos, types) of the complexes of the list that match `el`; -1 when none do. */
export function matchSpecificity(el: SelNode, selector: string): number {
	const list = compileSelector(selector);
	if (!list) return -1;
	let best = -1;
	for (const cx of list) {
		if (!matchComplex(el, cx, null)) continue;
		let a = 0,
			b = 0,
			c = 0;
		for (const k of cx.compounds) {
			if (k.id) a++;
			b += k.classes.length + k.attrs.length + k.pseudos.length;
			if (k.tag) c++;
		}
		best = Math.max(best, a * 10000 + b * 100 + c);
	}
	return best;
}

/** Descendants of `root` (document order) matching the selector; `first` stops at the first match. */
export function queryAll(root: SelNode, selector: string, first = false): SelNode[] {
	const list = compileSelector(selector);
	const out: SelNode[] = [];
	if (!list) return out;
	const scope = root.nodeType === 1 ? root : null;
	const walk = (n: SelNode): boolean => {
		for (const ch of n.childNodes) {
			if (ch.nodeType !== 1) continue;
			if (list.some((cx) => matchComplex(ch, cx, scope))) {
				out.push(ch);
				if (first) return true;
			}
			if (walk(ch)) return true;
		}
		return false;
	};
	walk(root);
	return out;
}
