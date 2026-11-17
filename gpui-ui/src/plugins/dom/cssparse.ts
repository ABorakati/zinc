// CSS text parsing with no dependencies: declaration lists (style="..." / el.style.cssText) and flat stylesheets
// (selector { declarations }, @media/@keyframes/@font-face blocks skipped). Conversion to GPUIX styles is in css.ts.

const strip = (s: string) => s.replace(/\/\*[\s\S]*?\*\//g, "");

/** Split on `sep` outside quotes and parentheses. */
function splitTop(s: string, sep: string): string[] {
	const out: string[] = [];
	let depth = 0;
	let quote = "";
	let start = 0;
	for (let i = 0; i < s.length; i++) {
		const ch = s[i];
		if (quote) {
			if (ch === "\\") i++;
			else if (ch === quote) quote = "";
		} else if (ch === '"' || ch === "'") quote = ch;
		else if (ch === "(") depth++;
		else if (ch === ")") depth--;
		else if (ch === sep && depth === 0) {
			out.push(s.slice(start, i));
			start = i + 1;
		}
	}
	out.push(s.slice(start));
	return out;
}

/** "a: b; --c: d" -> [["a","b"],["--c","d"]]. Names are lower-cased (custom properties keep their case); `!important` is dropped. */
export function parseDeclarations(text: string): [string, string][] {
	const out: [string, string][] = [];
	for (const part of splitTop(strip(text), ";")) {
		const i = part.indexOf(":");
		if (i < 0) continue;
		let name = part.slice(0, i).trim();
		const value = part
			.slice(i + 1)
			.replace(/!\s*important\s*$/i, "")
			.trim();
		if (!name || !value) continue;
		if (!name.startsWith("--")) name = name.toLowerCase();
		out.push([name, value]);
	}
	return out;
}

export interface CssRule {
	selector: string;
	decls: [string, string][];
	/** source order, for the cascade tie-break */
	order: number;
}

/** Flat rules of a stylesheet. At-rules with blocks are skipped (nested @media content is ignored, not applied). */
export function parseStylesheet(text: string): CssRule[] {
	const src = strip(text);
	const rules: CssRule[] = [];
	let i = 0;
	let order = 0;
	while (i < src.length) {
		while (i < src.length && /\s/.test(src[i])) i++;
		if (i >= src.length) break;
		if (src[i] === "@") {
			// statement at-rule (@import ...;) or block at-rule (@media ... { ... })
			const semi = src.indexOf(";", i);
			const brace = src.indexOf("{", i);
			if (brace < 0 || (semi >= 0 && semi < brace)) {
				i = semi < 0 ? src.length : semi + 1;
			} else i = skipBlock(src, brace);
			continue;
		}
		const open = src.indexOf("{", i);
		if (open < 0) break;
		const close = skipBlock(src, open);
		const selector = src.slice(i, open).trim();
		const body = src.slice(open + 1, close - 1);
		i = close;
		if (selector && !selector.includes("{")) rules.push({ selector, decls: parseDeclarations(body), order: order++ });
	}
	return rules;
}

/** Index just past the `}` matching the `{` at `open`. */
function skipBlock(s: string, open: number): number {
	let depth = 0;
	let quote = "";
	for (let i = open; i < s.length; i++) {
		const ch = s[i];
		if (quote) {
			if (ch === "\\") i++;
			else if (ch === quote) quote = "";
		} else if (ch === '"' || ch === "'") quote = ch;
		else if (ch === "{") depth++;
		else if (ch === "}" && --depth === 0) return i + 1;
	}
	return s.length;
}

/** Whitespace-separated value tokens, keeping function calls like rgb(1, 2, 3) whole. */
export function splitValue(v: string): string[] {
	const out: string[] = [];
	let depth = 0;
	let cur = "";
	for (const ch of v.trim()) {
		if (ch === "(") depth++;
		else if (ch === ")") depth--;
		if (/\s/.test(ch) && depth === 0) {
			if (cur) out.push(cur);
			cur = "";
		} else cur += ch;
	}
	if (cur) out.push(cur);
	return out;
}
