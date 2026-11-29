// Bun test: the persistent per-document session glue (citeproc_session.js) must give the same
// output after any sequence of incremental updates as a full format of the final document.
// Loaded the same way the browser build ships it (wrap head + citeproc + wrap tail + helpers +
// session). The Rust test `session_matches_full_format_*` checks the same on QuickJS.
//
// Run:  bun test gpui-rs/crates/zn-cite-runtime/js
import { describe, expect, test } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";

const here = import.meta.dir;
const repo = resolve(here, "../../../..");
const fixtures = join(repo, "core/test/cite/fixtures");
const extra = join(here, "../tests/fixtures");
const citeprocPath = [process.env.ZN_CITEPROC_JS, join(repo, "core/node_modules/citeproc/citeproc_commonjs.js")].find(
	(p): p is string => !!p && existsSync(p),
);
const read = (p: string) => readFileSync(p, "utf8");

type Session = (op: string, argsJson: string) => string;
function loadGlue(): { session: Session; formatDocument: (...a: string[]) => string } {
	const g = globalThis as any;
	delete g.CSL;
	delete g.__znSession;
	const bundle =
		read(join(here, "citeproc_wrap_head.js")) +
		read(citeprocPath!) +
		read(join(here, "citeproc_wrap_tail.js")) +
		read(join(here, "citeproc_helpers.js")) +
		read(join(here, "citeproc_session.js"));
	(0, eval)(bundle);
	return { session: g.__znSession, formatDocument: g.__znFormatDocument };
}

// xorshift32: deterministic sequences, reproducible from the seed in a failure message
function rng(seed: number) {
	let x = seed >>> 0 || 1;
	return (n: number) => {
		x ^= x << 13;
		x >>>= 0;
		x ^= x >>> 17;
		x ^= x << 5;
		x >>>= 0;
		return x % n;
	};
}

// Few family names and years so author-date styles must disambiguate (year suffixes, given names).
function makeItems(n: number) {
	const fam = ["Smith", "Jones", "Smith", "Brown", "Lee"];
	const giv = ["Jane", "Alan", "John", "Mary", "Kim"];
	return Array.from({ length: n }, (_, i) => ({
		id: `IT${i}`,
		type: i % 4 === 3 ? "book" : "article-journal",
		title: `Study number ${i} of recovery`,
		author: [{ family: fam[i % 5]!, given: giv[(i * 3) % 5]! }, ...(i % 3 === 0 ? [{ family: "Patel", given: "Ravi" }] : [])],
		"container-title": "Journal of Tests",
		publisher: "Test Press",
		volume: String(1 + (i % 7)),
		page: `${10 + i}-${20 + i}`,
		issued: { "date-parts": [[2018 + (i % 3)]] },
	}));
}

interface Cl {
	id: string;
	items: { id: string; locator?: string; label?: string }[];
	noteIndex?: number;
}

const STYLES: [string, string][] = [
	["apa", join(fixtures, "apa.csl")],
	["vancouver", join(fixtures, "vancouver.csl")],
	["ieee", join(extra, "ieee.csl")],
	["chicago-note", join(extra, "chicago-note.csl")],
	["oscola", join(extra, "oscola.csl")],
];

describe.skipIf(!citeprocPath)("citeproc-js document sessions", () => {
	const glue = loadGlue();
	const locale = read(join(fixtures, "locales-en-US.xml"));
	const call = (op: string, a: unknown) => JSON.parse(glue.session(op, JSON.stringify(a)));

	for (const [name, path] of STYLES) {
		const styleXml = read(path);
		const note = /class="note"/.test(styleXml.slice(0, 2000));
		test(`${name}: random insert/edit/delete/move sequences equal a full format`, () => {
			const seeds = process.env.ZN_SESSION_SEEDS ? Array.from({ length: Number(process.env.ZN_SESSION_SEEDS) }, (_, i) => i + 1) : [1, 7, 42];
			let ops = 0;
			let rebuilt = 0;
			for (const seed of seeds) {
				const r = rng(seed * 7919 + name.length);
				const items = makeItems(14);
				let doc: Cl[] = [];
				let next = 0;
				const randCluster = (id: string): Cl => {
					const k = 1 + r(3);
					const ids = new Set<string>();
					// repeats of a few items make ibid./subsequent forms common in note styles
					while (ids.size < k) ids.add(`IT${r(2) ? r(4) : r(14)}`);
					return { id, items: [...ids].map((i) => (r(3) === 0 ? { id: i, locator: String(1 + r(30)), label: "page" } : { id: i })) };
				};
				const ctx = (list: Cl[]) => list.map((c, i) => [c.id, note ? i + 1 : 0] as [string, number]);
				const withNotes = () => doc.map((c, i) => ({ ...c, noteIndex: note ? i + 1 : 0 }));
				const key = `${name}-${seed}`;
				const texts = new Map<string, string>();
				const apply = (out: any) => {
					ops++;
					if (out.rebuilt) rebuilt++;
					for (const ch of out.changes) texts.set(ch.id, ch.text);
					for (const id of out.removed) texts.delete(id);
				};
				for (let i = 0; i < 6; i++) doc.push(randCluster(`k${next++}`));
				apply(call("open", { key, styleXml, localeXml: locale, format: "html", items, clusters: withNotes() }));
				let prev: unknown = null;
				for (let step = 0; step < 40; step++) {
					const op = doc.length < 2 ? 0 : r(10);
					const kind = op < 4 ? "insert" : op < 7 ? "edit" : op < 9 ? "delete" : "move";
					if (op < 4) {
						const at = r(doc.length + 1);
						const c = randCluster(`k${next++}`);
						doc.splice(at, 0, c);
						apply(call("update", { key, cluster: { ...c, noteIndex: note ? at + 1 : 0 }, pre: ctx(doc).slice(0, at), post: ctx(doc).slice(at + 1) }));
					} else if (op < 7) {
						const at = r(doc.length);
						doc[at] = randCluster(doc[at]!.id);
						apply(call("update", { key, cluster: { ...doc[at]!, noteIndex: note ? at + 1 : 0 }, pre: ctx(doc).slice(0, at), post: ctx(doc).slice(at + 1) }));
					} else if (op < 9) {
						const at = r(doc.length);
						const [gone] = doc.splice(at, 1);
						apply(call("remove", { key, ids: [gone!.id], order: ctx(doc) }));
					} else {
						const from = r(doc.length);
						const [c] = doc.splice(from, 1);
						const at = r(doc.length + 1);
						doc.splice(at, 0, c!);
						apply(call("update", { key, cluster: { ...c!, noteIndex: note ? at + 1 : 0 }, pre: ctx(doc).slice(0, at), post: ctx(doc).slice(at + 1) }));
					}
					const full = call("open", { key: "full", styleXml, localeXml: locale, format: "html", items, clusters: withNotes(), wantBibliography: true });
					const got = doc.map((c) => texts.get(c.id) ?? "<missing>");
					if (JSON.stringify(got) !== JSON.stringify(full.citations)) {
						const detail = got.map((g, i) => (g === full.citations[i] ? "" : `#${i} got  ${g}\n#${i} want ${full.citations[i]}\n`)).join("");
						const dump = process.env.ZN_DEBUG_SESSION ? `before: ${JSON.stringify(prev, null, 1)}\nafter: ${JSON.stringify(doc.map((c, i) => [c.id, c.items.map((x) => x.id + (x.locator ? "@" + x.locator : "")).join(","), full.citations[i]]), null, 1)}` : "";
						throw new Error(`diverged: seed ${seed} step ${step} after ${kind}\n${detail}${dump}`);
					}
					prev = doc.map((c, i) => [c.id, c.items.map((x) => x.id + (x.locator ? "@" + x.locator : "")).join(","), full.citations[i]]);
					expect([...texts.keys()].sort()).toEqual(doc.map((c) => c.id).sort());
					expect(call("bibliography", { key }).bibliography).toBe(full.bibliography);
				}
				call("close", { key });
			}
			if (process.env.ZN_SESSION_SEEDS) console.log(`${name}: ${ops} operations, ${rebuilt} took a full pass`);
		}, 600_000);
	}

	test("open with item-id clusters equals __znFormatDocument", () => {
		const items = makeItems(8);
		const clusters = [["IT0"], ["IT1", "IT0"], ["IT0"], ["IT5"], ["missing"], ["IT5", "IT2"]];
		for (const [, path] of STYLES) {
			const styleXml = read(path);
			const full = JSON.parse(glue.formatDocument(styleXml, locale, JSON.stringify(items), JSON.stringify(clusters), "text"));
			const s = call("open", { key: "ids", styleXml, localeXml: locale, format: "text", items, clusters, wantBibliography: true });
			expect(s.citations).toEqual(full.citations);
			expect(s.bibliography).toBe(full.bibliography);
		}
	});

	test("item data changes reformat dependent clusters", () => {
		const items = makeItems(4);
		const styleXml = read(join(fixtures, "apa.csl"));
		call("open", { key: "items", styleXml, localeXml: locale, format: "text", items, clusters: [{ id: "a", items: [{ id: "IT1" }] }] });
		const out = call("updateItems", { key: "items", items: [{ ...items[1], author: [{ family: "Zed", given: "Q" }] }] });
		expect(out.changes).toHaveLength(1);
		expect(out.changes[0].text).toContain("Zed");
	});

	test("missing, stale and evicted sessions report their codes", () => {
		expect(() => call("update", { key: "nope", cluster: { id: "x", items: [] }, pre: [], post: [] })).toThrow(/ZN_SESSION_MISSING/);
		const styleXml = read(join(fixtures, "apa.csl"));
		const items = makeItems(3);
		call("open", { key: "st", styleXml, localeXml: locale, format: "text", items, clusters: [{ id: "a", items: [{ id: "IT0" }] }] });
		expect(() => call("update", { key: "st", cluster: { id: "b", items: [{ id: "IT1" }] }, pre: [["zzz", 0]], post: [] })).toThrow(/ZN_SESSION_STALE/);
		expect(() => call("bibliography", { key: "st" })).toThrow(/ZN_SESSION_MISSING/); // a stale request drops it
		for (let i = 0; i < 6; i++) call("open", { key: `lru${i}`, styleXml, localeXml: locale, format: "text", items, clusters: [], cap: 3 });
		expect(call("stats", {}).keys).toEqual(["lru3", "lru4", "lru5"]);
		call("open", { key: "x", styleXml, localeXml: locale, format: "text", items, clusters: [], cap: 4 });
	});
});
