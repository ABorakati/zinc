// The query parser the add-in's library search uses (copied from core/src/search.ts parseQuery; the FTS index code stays in the core).

export interface Term {
	text: string; // words separated by single spaces
	prefix: boolean;
}

// Split user input into safe terms: bare words, "quoted phrases", and a trailing * for prefix match.
export function parseQuery(q: string): Term[] {
	const terms: Term[] = [];
	const re = /"([^"]*)"|(\S+)/g;
	let m: RegExpExecArray | null;
	while ((m = re.exec(q)) !== null) {
		const raw = m[1] ?? m[2];
		const prefix = m[2] !== undefined && raw.endsWith("*");
		const words = raw.split(/[^\p{L}\p{N}]+/u).filter(Boolean);
		if (words.length === 0) continue;
		terms.push({ text: words.join(" "), prefix });
	}
	return terms.slice(0, 32);
}
