// SPDX-License-Identifier: Apache-2.0

/**
 * Tiny HTML parser and selector engine for extractor tests. The extension has no DOM dependency
 * (zero third-party test deps), so this implements only what `multi_extract.ts` reads:
 * `querySelector(All)` with tag / `.class` / `#id` / `[attr]` / `[attr op "value"]` compounds,
 * descendant combinators and selector lists, plus `getAttribute`, `textContent`, `tagName`,
 * `parentElement`, and `nextElementSibling`. Fixtures must use explicit closing tags.
 */

const VOID_TAGS: Record<string, true> = { br: true, hr: true, img: true, input: true, link: true, meta: true, wbr: true };
const ENTITIES: Record<string, string> = {
	amp: "&",
	lt: "<",
	gt: ">",
	quot: '"',
	apos: "'",
	nbsp: "\u00a0",
	ndash: "\u2013",
};

function decode(text: string): string {
	return text.replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (whole, body: string) => {
		if (body[0] === "#") {
			const code = body[1]!.toLowerCase() === "x" ? parseInt(body.slice(2), 16) : Number(body.slice(1));
			return String.fromCodePoint(code);
		}
		return ENTITIES[body.toLowerCase()] ?? whole;
	});
}

interface AttrTest {
	name: string;
	op?: string;
	value?: string;
	ignoreCase: boolean;
}

interface Compound {
	tag?: string;
	attrs: AttrTest[];
}

function parseCompound(source: string): Compound {
	const m = source.match(/^([a-zA-Z][\w-]*|\*)?((?:\.[\w-]+|#[\w-]+|\[[^\]]+\])*)$/);
	if (!m) throw new Error(`mini_dom: unsupported selector "${source}"`);
	const attrs: AttrTest[] = [];
	for (const part of m[2]!.match(/\.[\w-]+|#[\w-]+|\[[^\]]+\]/g) ?? []) {
		if (part[0] === ".") {
			attrs.push({ name: "class", op: "~=", value: part.slice(1), ignoreCase: false });
		} else if (part[0] === "#") {
			attrs.push({ name: "id", op: "=", value: part.slice(1), ignoreCase: false });
		} else {
			const a = part.match(/^\[\s*([\w-]+)\s*(?:([*^$~|]?=)\s*"?([^"\]]*?)"?)?\s*(\si)?\s*\]$/);
			if (!a) throw new Error(`mini_dom: unsupported attribute selector "${part}"`);
			attrs.push({ name: a[1]!, op: a[2], value: a[3], ignoreCase: Boolean(a[4]) });
		}
	}
	return { tag: m[1] && m[1] !== "*" ? m[1].toUpperCase() : undefined, attrs };
}

function parseSelector(selector: string): Compound[][] {
	return selector
		.split(/,(?![^[]*\])/)
		.map((chain) => chain.trim().split(/\s+(?![^[]*\])/).map(parseCompound));
}

export class MiniElement {
	readonly tagName: string;
	readonly attrs: Record<string, string>;
	readonly nodes: Array<MiniElement | string> = [];
	parentElement: MiniElement | null = null;

	constructor(tag: string, attrs: Record<string, string> = {}) {
		this.tagName = tag.toUpperCase();
		this.attrs = attrs;
	}

	get children(): MiniElement[] {
		return this.nodes.filter((n): n is MiniElement => typeof n !== "string");
	}

	get textContent(): string {
		return this.nodes.map((n) => (typeof n === "string" ? n : n.textContent)).join("");
	}

	get nextElementSibling(): MiniElement | null {
		const siblings = this.parentElement?.children ?? [];
		return siblings[siblings.indexOf(this) + 1] ?? null;
	}

	getAttribute(name: string): string | null {
		return this.attrs[name.toLowerCase()] ?? null;
	}

	private matchesCompound(c: Compound): boolean {
		if (c.tag && c.tag !== this.tagName) return false;
		return c.attrs.every((t) => {
			const raw = this.attrs[t.name.toLowerCase()];
			if (raw === undefined) return false;
			if (!t.op) return true;
			const actual = t.ignoreCase ? raw.toLowerCase() : raw;
			const want = t.ignoreCase ? t.value!.toLowerCase() : t.value!;
			switch (t.op) {
				case "=":
					return actual === want;
				case "^=":
					return actual.startsWith(want);
				case "$=":
					return actual.endsWith(want);
				case "*=":
					return actual.includes(want);
				case "~=":
					return actual.split(/\s+/).includes(want);
				default:
					throw new Error(`mini_dom: unsupported operator ${t.op}`);
			}
		});
	}

	private matchesChain(chain: Compound[]): boolean {
		if (!this.matchesCompound(chain[chain.length - 1]!)) return false;
		let ancestor = this.parentElement;
		for (let i = chain.length - 2; i >= 0; i--) {
			while (ancestor && !ancestor.matchesCompound(chain[i]!)) ancestor = ancestor.parentElement;
			if (!ancestor) return false;
			ancestor = ancestor.parentElement;
		}
		return true;
	}

	querySelectorAll(selector: string): MiniElement[] {
		const chains = parseSelector(selector);
		const found: MiniElement[] = [];
		const walk = (node: MiniElement): void => {
			for (const child of node.children) {
				if (chains.some((chain) => child.matchesChain(chain))) found.push(child);
				walk(child);
			}
		};
		walk(this);
		return found;
	}

	querySelector(selector: string): MiniElement | null {
		return this.querySelectorAll(selector)[0] ?? null;
	}
}

/** Parse well-formed HTML into a `Document`-shaped object (cast for the extractor). */
export function parseHtml(html: string): Document {
	const root = new MiniElement("html");
	let current = root;
	const token =
		/<!--[\s\S]*?-->|<\/([a-zA-Z][\w:-]*)\s*>|<([a-zA-Z][\w:-]*)((?:\s+[^\s=>/]+(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+))?)*)\s*(\/?)>|([^<]+)/g;
	for (const m of html.matchAll(token)) {
		if (m[1]) {
			const name = m[1].toUpperCase();
			let node: MiniElement | null = current;
			while (node && node !== root && node.tagName !== name) node = node.parentElement;
			if (node && node !== root) current = node.parentElement ?? root;
		} else if (m[2]) {
			const attrs: Record<string, string> = {};
			for (const a of m[3]!.matchAll(/([^\s=>/]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g)) {
				attrs[a[1]!.toLowerCase()] = decode(a[2] ?? a[3] ?? a[4] ?? "");
			}
			const el = new MiniElement(m[2], attrs);
			el.parentElement = current;
			current.nodes.push(el);
			if (!m[4] && !VOID_TAGS[m[2].toLowerCase()]) current = el;
		} else if (m[5] !== undefined) {
			current.nodes.push(decode(m[5]));
		}
	}
	return root as unknown as Document;
}
