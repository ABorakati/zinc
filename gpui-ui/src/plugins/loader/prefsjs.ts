// prefs.js default files: lines of `pref("name", value);` (and `user_pref`/`sticky_pref`) with // and /* */ comments.
import type { PrefValue } from "../contract";

const CALL = /^(?:sticky_|user_)?pref$/;

export function parsePrefsJs(src: string): Record<string, PrefValue> {
	const out: Record<string, PrefValue> = {};
	let i = 0;
	const n = src.length;
	const skipWs = () => {
		for (;;) {
			while (i < n && /\s/.test(src[i]!)) i++;
			if (src.startsWith("//", i)) while (i < n && src[i] !== "\n") i++;
			else if (src.startsWith("/*", i)) {
				const end = src.indexOf("*/", i + 2);
				i = end < 0 ? n : end + 2;
			} else return;
		}
	};
	const str = (): string | null => {
		const q = src[i];
		if (q !== '"' && q !== "'") return null;
		let s = "";
		i++;
		while (i < n && src[i] !== q) {
			if (src[i] === "\\") {
				const c = src[i + 1];
				if (c === "n") s += "\n";
				else if (c === "t") s += "\t";
				else if (c === "u" && /^[0-9a-fA-F]{4}$/.test(src.slice(i + 2, i + 6))) {
					s += String.fromCharCode(Number.parseInt(src.slice(i + 2, i + 6), 16));
					i += 4;
				} else s += c ?? "";
				i += 2;
			} else s += src[i++];
		}
		i++;
		return s;
	};
	while (i < n) {
		skipWs();
		const m = /^[A-Za-z_]+/.exec(src.slice(i, i + 16));
		if (!m) {
			i++;
			continue;
		}
		i += m[0].length;
		if (!CALL.test(m[0])) continue;
		skipWs();
		if (src[i] !== "(") continue;
		i++;
		skipWs();
		const name = str();
		if (name === null) continue;
		skipWs();
		if (src[i] !== ",") continue;
		i++;
		skipWs();
		const q = src[i];
		if (q === '"' || q === "'") {
			const v = str();
			if (v !== null) out[name] = v;
		} else {
			const lit = /^(true|false|-?\d+(?:\.\d+)?)/.exec(src.slice(i, i + 32));
			if (lit) {
				out[name] = lit[1] === "true" ? true : lit[1] === "false" ? false : Number(lit[1]);
				i += lit[1]!.length;
			}
		}
	}
	return out;
}
