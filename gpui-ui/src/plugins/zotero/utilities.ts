// Zotero.Utilities / Zotero.Date / Zotero.Promise: the pure helpers plugins reach for. Behaviour follows Zotero's where the corpus
// uses it; the parts of Zotero.Utilities that need the translator framework (HTTP/DOM helpers, CSL export) are left out.
import { createHash, randomInt } from "node:crypto";

const ALLOWED_KEY_CHARS = "23456789ABCDEFGHIJKLMNPQRSTUVWXYZ";

const SMALL_WORDS = new Set("a an and as at but by en for if in nor of on or per the to v v. vs vs. via with".split(" "));

function capitalizeName(s: string): string {
	return (
		s
			.toLowerCase()
			.replace(/(^|[\s\-'’.(])([a-zà-ÿ])/g, (_m, p: string, c: string) => p + c.toUpperCase())
			// Mc / Mac prefixes keep their second capital ("McDonald"), as Zotero does for McX only
			.replace(/\bMc([a-z])/g, (_m, c: string) => "Mc" + c.toUpperCase())
	);
}

function capitalizeTitle(s: string, force = false): string {
	if (!s) return s;
	const lower = force ? s.toLowerCase() : s;
	const words = lower.split(/(\s+)/);
	let first = true;
	return words
		.map((w, i) => {
			if (/^\s*$/.test(w)) return w;
			const isFirst = first;
			first = false;
			const last = i >= words.length - 1;
			if (!isFirst && !last && SMALL_WORDS.has(w.toLowerCase())) return w.toLowerCase();
			// leave words that already carry capitals ("DNA", "iPhone") alone unless forced
			if (!force && /[A-Z]/.test(w.slice(1))) return w;
			return w.charAt(0).toUpperCase() + w.slice(1);
		})
		.join("");
}

function sentenceCase(s: string): string {
	if (!s) return s;
	return s
		.split(/([.!?:]\s+)/)
		.map((part, i) => {
			if (i % 2) return part;
			const w = part.split(/(\s+)/);
			return w
				.map((x, j) => {
					if (j === 0) return x.charAt(0).toUpperCase() + x.slice(1);
					// acronyms and mixed-case words survive; ordinary capitalised words are lowered
					return /^[A-Z][a-z]+$/.test(x) ? x.toLowerCase() : x;
				})
				.join("");
		})
		.join("");
}

function htmlSpecialChars(s: unknown): string {
	return String(s ?? "")
		.replace(/&/g, "&amp;")
		.replace(/</g, "&lt;")
		.replace(/>/g, "&gt;")
		.replace(/"/g, "&quot;")
		.replace(/'/g, "&#039;");
}

function unescapeHTML(s: string): string {
	const named: Record<string, string> = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " " };
	return String(s ?? "").replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (m, e: string) => {
		if (e[0] === "#") {
			const n = e[1].toLowerCase() === "x" ? parseInt(e.slice(2), 16) : parseInt(e.slice(1), 10);
			return Number.isFinite(n) ? String.fromCodePoint(n) : m;
		}
		return named[e.toLowerCase()] ?? m;
	});
}

function randomString(len = 8, chars = ALLOWED_KEY_CHARS): string {
	let out = "";
	for (let i = 0; i < len; i++) out += chars.charAt(randomInt(chars.length));
	return out;
}

/** Zotero's extractExtraFields: "Key: value" lines of Extra become fields; the rest stays in `extra`. */
function extractExtraFields(extra: string, _item?: unknown, additionalFields?: string[]) {
	const fields = new Map<string, string>();
	const lines = String(extra ?? "").split(/\n/);
	const keep: string[] = [];
	let itemType: string | undefined;
	let scanning = true;
	for (const line of lines) {
		const m = scanning ? /^([a-zA-Z][a-zA-Z \-]*?):\s*(.+)$/.exec(line) : null;
		if (m) {
			const key = m[1].trim();
			if (key === "type") itemType = m[2].trim();
			else if (!fields.has(key)) fields.set(key, m[2]);
			continue;
		}
		scanning = false; // only the leading block of such lines is parsed, as in Zotero
		keep.push(line);
	}
	void additionalFields;
	return { itemType, fields, extra: keep.join("\n") };
}

export function createUtilities() {
	const Internal = {
		md5(input: string | Uint8Array, binary = false): string {
			const h = createHash("md5").update(input as string);
			return binary ? h.digest("latin1") : h.digest("hex");
		},
		extractExtraFields,
		/** no clipboard, no DOM: refuse loudly rather than pretend */
		getClipboard: () => null,
	};
	return {
		allowedKeyChars: ALLOWED_KEY_CHARS,
		Internal,
		trim: (s: string) => String(s ?? "").replace(/^[\s﻿\xA0]+|[\s﻿\xA0]+$/g, ""),
		trimInternal: (s: string) =>
			String(s ?? "")
				.replace(/[\r\n]+/g, " ")
				.replace(/\s+/g, " ")
				.trim(),
		superCleanString: (s: string) =>
			String(s ?? "")
				.replace(/^[\x00-\x27\x29-\x2F\x3A-\x40\x5B-\x60\x7B-\x7F\s]+/, "")
				.replace(/[\x00-\x28\x2A-\x2F\x3A-\x40\x5B-\x60\x7B-\x7F\s]+$/, ""),
		cleanString: (s: string) => String(s ?? "").replace(/^[\s\xA0]+|[\s\xA0]+$/g, ""),
		cleanTags: (s: string) =>
			String(s ?? "")
				.replace(/<br\s*\/?>/gi, "\n")
				.replace(/<\/?[^>]+>/g, ""),
		cleanDOI(s: string): string | false {
			const m = /10\.[0-9]{4,}\/[^\s"<>]*[^\s"<>.,;:)]/.exec(String(s ?? ""));
			return m ? m[0] : false;
		},
		cleanISBN(s: string): string | false {
			const t = String(s ?? "").replace(/[\s-]/g, "");
			const m = /\b(97[89]\d{10}|\d{9}[\dXx])\b/.exec(t);
			return m ? m[1].toUpperCase() : false;
		},
		cleanISSN(s: string): string | false {
			const m = /\b(\d{4})-?(\d{3}[\dXx])\b/.exec(String(s ?? ""));
			return m ? `${m[1]}-${m[2].toUpperCase()}` : false;
		},
		capitalizeName,
		capitalizeTitle,
		titleCase: capitalizeTitle,
		sentenceCase,
		htmlSpecialChars,
		unescapeHTML,
		text2html(s: string, singleNewlineIsParagraph = false): string {
			const esc = htmlSpecialChars(s).replace(/\t/g, "&nbsp;&nbsp;&nbsp;&nbsp;");
			const paras = (singleNewlineIsParagraph ? esc.split(/\n+/) : esc.split(/\n{2,}/)).map((p) => p.replace(/\n/g, "<br/>"));
			return paras.map((p) => `<p>${p}</p>`).join("");
		},
		randomString,
		removeDiacritics: (s: string) =>
			String(s ?? "")
				.normalize("NFD")
				.replace(/[̀-ͯ]/g, ""),
		isInt: (v: unknown) => typeof v === "number" && Number.isInteger(v),
		isHTTPURL: (s: string, allowNoScheme = false) =>
			/^https?:\/\/[^\s/]+/i.test(s) || (allowNoScheme && /^[^\s/]+\.[a-z]{2,}(\/|$)/i.test(s)),
		arrayDiff<T>(a: T[], b: T[]): T[] {
			const s = new Set(b);
			return a.filter((x) => !s.has(x));
		},
		arrayEquals<T>(a: T[], b: T[]): boolean {
			return a.length === b.length && a.every((x, i) => x === b[i]);
		},
		arrayShuffle<T>(a: T[]): T[] {
			for (let i = a.length - 1; i > 0; i--) {
				const j = randomInt(i + 1);
				[a[i], a[j]] = [a[j], a[i]];
			}
			return a;
		},
		debounce<A extends unknown[]>(fn: (...a: A) => void, wait = 250) {
			let t: ReturnType<typeof setTimeout> | undefined;
			return (...a: A) => {
				if (t) clearTimeout(t);
				t = setTimeout(() => fn(...a), wait);
			};
		},
		throttle<A extends unknown[]>(fn: (...a: A) => void, wait = 250) {
			let last = 0;
			return (...a: A) => {
				const now = Date.now();
				if (now - last >= wait) {
					last = now;
					fn(...a);
				}
			};
		},
	};
}

// ---- Zotero.Date ----

const MONTHS = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
const pad = (n: number, w = 2) => String(n).padStart(w, "0");

interface ParsedDate {
	year?: number;
	month?: number; // 0-based, as Zotero
	day?: number;
	part?: string;
	order?: string;
}

export function createZoteroDate() {
	/** Zotero.Date.strToDate: ISO, "Month D, YYYY", "D Month YYYY", "M/D/YYYY" (month first), bare year. */
	function strToDate(str: string): ParsedDate {
		const s = String(str ?? "").trim();
		const out: ParsedDate = {};
		let m: RegExpExecArray | null;
		if ((m = /^(\d{4})(?:-(\d{1,2})(?:-(\d{1,2}))?)?(?:[T ].*)?$/.exec(s))) {
			out.year = +m[1];
			if (m[2] && +m[2] >= 1 && +m[2] <= 12) out.month = +m[2] - 1;
			if (m[3]) out.day = +m[3];
			out.order = "y" + (m[2] ? "m" : "") + (m[3] ? "d" : "");
			return out;
		}
		const mon = (name: string) => MONTHS.findIndex((x) => x.slice(0, 3) === name.slice(0, 3).toLowerCase());
		if ((m = /^([A-Za-z]{3,9})\.?\s+(?:(\d{1,2})(?:st|nd|rd|th)?,?\s+)?(\d{4})$/.exec(s)) && mon(m[1]) >= 0) {
			return { year: +m[3], month: mon(m[1]), ...(m[2] ? { day: +m[2] } : {}), order: "m" + (m[2] ? "d" : "") + "y" };
		}
		if ((m = /^(\d{1,2})(?:st|nd|rd|th)?\s+([A-Za-z]{3,9})\.?,?\s+(\d{4})$/.exec(s)) && mon(m[2]) >= 0) {
			return { year: +m[3], month: mon(m[2]), day: +m[1], order: "dmy" };
		}
		if ((m = /^(\d{1,2})[/.-](\d{1,2})[/.-](\d{4})$/.exec(s))) {
			return { year: +m[3], month: +m[1] - 1, day: +m[2], order: "mdy" };
		}
		if ((m = /\b(\d{4})\b/.exec(s))) out.year = +m[1];
		out.part = s;
		return out;
	}
	function strToISO(str: string): string | false {
		const d = strToDate(str);
		if (d.year === undefined) return false;
		let out = pad(d.year, 4);
		if (d.month !== undefined) {
			out += "-" + pad(d.month + 1);
			if (d.day !== undefined) out += "-" + pad(d.day);
		}
		return out;
	}
	const sqlRe = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/;
	return {
		strToDate,
		strToISO,
		isSQLDate: (s: string) => sqlRe.test(String(s)),
		isSQLDateTime: (s: string) => sqlRe.test(String(s)),
		/** "YYYY-MM-DD HH:MM:SS", UTC unless toLocal */
		dateToSQL(d: Date, toUTC = false): string {
			return toUTC
				? `${pad(d.getUTCFullYear(), 4)}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}`
				: `${pad(d.getFullYear(), 4)}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
		},
		sqlToDate(sql: string, isUTC = false): Date | false {
			if (!sqlRe.test(String(sql))) return false;
			const d = new Date(sql.replace(" ", "T") + (isUTC ? "Z" : ""));
			return Number.isNaN(d.getTime()) ? false : d;
		},
		getUnixTimestamp: () => Math.floor(Date.now() / 1000),
		dateToISO: (d: Date) => d.toISOString().replace(/\.\d{3}Z$/, "Z"),
	};
}

// ---- Zotero.Promise ----

/** Zotero.Promise: a Promise with Zotero's statics (delay, defer, try, coroutine, each). */
export class ZoteroPromise<T> extends Promise<T> {
	static delay(ms: number): Promise<void> {
		return new Promise((r) => setTimeout(r, ms));
	}
	static defer<T = unknown>() {
		let resolve!: (v: T | PromiseLike<T>) => void;
		let reject!: (e: unknown) => void;
		const promise = new Promise<T>((res, rej) => ((resolve = res), (reject = rej)));
		return { promise, resolve, reject };
	}
	static try<T, A extends unknown[] = []>(fn: (...args: A) => T | PromiseLike<T>, ...args: A): Promise<T> {
		return new Promise<T>((res) => res(fn(...args)));
	}
	/** Bluebird-style coroutine: a generator that yields promises */
	static coroutine<A extends unknown[], R>(gen: (...a: A) => Generator<unknown, R, unknown>) {
		return (...args: A): Promise<R> =>
			new Promise<R>((resolve, reject) => {
				const it = gen(...args);
				const step = (method: "next" | "throw", arg?: unknown) => {
					let r: IteratorResult<unknown, R>;
					try {
						r = method === "next" ? it.next(arg) : it.throw(arg);
					} catch (e) {
						return reject(e);
					}
					if (r.done) return resolve(r.value);
					Promise.resolve(r.value).then(
						(v) => step("next", v),
						(e) => step("throw", e),
					);
				};
				step("next");
			});
	}
	static async each<T>(list: Iterable<T>, fn: (x: T, i: number) => unknown): Promise<void> {
		let i = 0;
		for (const x of list) await fn(x, i++);
	}
}
