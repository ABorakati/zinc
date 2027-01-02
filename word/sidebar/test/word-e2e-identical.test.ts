// Real Word: is what the add-in puts in the document exactly what Zotero's own formatter produces?
//
// For several real styles (author-date, numeric, note), the test builds a document in a private INVISIBLE Word through
// the add-in (citations with page numbers, prefixes, several items, "suppress author", a repeat for ibid., an
// organisation as author, a name particle, italics inside a title), adds a bibliography, then reads the document back
// as Word stores it (its WordOpenXML: every run of text with its italic / bold / small caps / superscript flags) and
// compares each citation and each bibliography entry with a separate citeproc-js run set up the way Zotero sets it up
// (Zotero.Style.getCiteProc: parse_names off, wrap_url_and_doi on), over the same items in the same order.
// So it checks the whole path: formatting engine, rich text -> Word runs, footnotes, bibliography paragraphs.
//
// Off by default (it starts WINWORD.EXE, invisible, and needs Word installed). The add-in formats through Zinc, so it also
// needs a test Zinc (an empty in-memory library, never the user's):
//   cargo run --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --features zn-cite-runtime/v8 --bin zinc-cite-api
// then, from word/sidebar (build the harness first: pwsh word/build.ps1 -Harness):
//   ZN_WORD_E2E=1 ZN_CITE_API=http://127.0.0.1:<port> [ZN_CITE_ENGINE=citeproc-rs] [ZN_WORD_WORKERS=4] bun test test/word-e2e-identical.test.ts
// Runs styles across 3-4 parallel workers (default 4; set ZN_WORD_WORKERS=1..5 to override), each with its own
// harness process and hidden Word closed by PID on completion, failure, or interrupt.
// With the user's own Word open, also set ZN_HARNESS_ALLOW_OTHER_WORD=1.
// ZN_WORD_IDENTICAL_REPORT=<path> writes every comparison (also the matching ones) as Markdown.
// Builds a synthetic library in a temp folder; never touches data/library.sqlite.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { App, type Pick } from "../src/app";
import { type CitationData, keysOfCitationItem, parseFieldCode } from "../src/fields";
import { HARNESS_EXE, WordHarnessHost } from "./word-e2e-harness";
import { buildTestLibrary, type LibraryItem } from "./test-library";
const ENABLED = process.env.ZN_WORD_E2E === "1" && !!process.env.ZN_CITE_API;
const d = ENABLED ? describe : describe.skip;
const ROOT = join(import.meta.dir, "..", "..", "..");
const CORE_FIX = join(ROOT, "word", "shared", "fixtures", "cite");
const RT_FIX = join(ROOT, "gpui-rs", "crates", "zn-cite-runtime", "tests", "fixtures");
const STYLES: { id: string; file: string }[] = [
	// ids Zinc does not have built in, so it formats with exactly these files (the add-in sends them)
	{ id: "zn-test-apa", file: join(CORE_FIX, "apa.csl") },
	{ id: "zn-test-vancouver", file: join(CORE_FIX, "vancouver.csl") },
	{ id: "zn-test-ieee", file: join(RT_FIX, "ieee.csl") },
	{ id: "zn-test-chicago-note", file: join(RT_FIX, "chicago-note.csl") },
	{ id: "zn-test-oscola", file: join(RT_FIX, "oscola.csl") },
	// superscript citation numbers: the one run shape the others do not produce
	{ id: "zn-test-nature", file: join(ROOT, "gpui-rs", "crates", "zn-cite-runtime", "styles", "nature.csl") },
];
// Run the slower footnote styles first so 4 parallel workers finish together instead of trailing on a note style.
const RUN_ORDER = [
	...STYLES.filter((s) => s.id.includes("note") || s.id.includes("oscola")),
	...STYLES.filter((s) => !s.id.includes("note") && !s.id.includes("oscola")),
];
const REQUESTED_WORKERS = Number(process.env.ZN_WORD_WORKERS || 4);
const WORKER_COUNT = Math.max(
	1,
	Math.min(STYLES.length, Number.isFinite(REQUESTED_WORKERS) && REQUESTED_WORKERS >= 1 ? Math.floor(REQUESTED_WORKERS) : 4),
);

// ---------------------------------------------------------------- the library

const ITEMS: Record<string, any>[] = [
	{
		key: "IDEN0001",
		itemType: "journalArticle",
		title: "Liver transplantation outcomes in older recipients",
		creators: [
			{ creatorType: "author", firstName: "John", lastName: "Smith" },
			{ creatorType: "author", firstName: "Mary", lastName: "Jones" },
			{ creatorType: "author", firstName: "Peter", lastName: "Brown" },
		],
		date: "2019",
		publicationTitle: "Journal of Hepatology",
		volume: "70",
		issue: "3",
		pages: "412-420",
		DOI: "10.1016/j.jhep.2019.01.001",
	},
	{
		key: "IDEN0002",
		itemType: "book",
		title: "Graft survival: a clinical guide",
		creators: [{ creatorType: "author", firstName: "Anna", lastName: "Müller" }],
		date: "2020",
		publisher: "Oxford University Press",
		place: "Oxford",
		edition: "2",
	},
	{
		key: "IDEN0003",
		itemType: "bookSection",
		title: "Immunosuppression after kidney transplantation",
		creators: [
			{ creatorType: "author", firstName: "José", lastName: "García-López" },
			{ creatorType: "editor", firstName: "Raj", lastName: "Patel" },
		],
		bookTitle: "Transplant medicine",
		publisher: "Springer",
		place: "Cham",
		date: "2018",
		pages: "101-130",
	},
	{
		key: "IDEN0004",
		itemType: "report",
		title: "Global report on organ donation",
		creators: [{ creatorType: "author", name: "World Health Organization" }],
		institution: "World Health Organization",
		place: "Geneva",
		date: "2021",
	},
	{
		key: "IDEN0005",
		itemType: "journalArticle",
		title: "The role of <i>Escherichia coli</i> in graft infection",
		creators: [{ creatorType: "author", firstName: "Pieter", lastName: "van der Berg" }],
		date: "2017-05",
		publicationTitle: "Transplantation",
		volume: "101",
		issue: "5",
		pages: "e150-e158",
	},
	{
		key: "IDEN0006",
		itemType: "webpage",
		title: "Organ waiting list statistics",
		creators: [{ creatorType: "author", firstName: "Chen", lastName: "Lee" }],
		websiteTitle: "NHS Blood and Transplant",
		url: "https://www.example.org/stats",
		accessDate: "2024-03-01",
		date: "2023",
	},
];

/** The document every style is tried on: [items, locator, prefix, suppress author] per citation, in order. */
const DOC: { text: string; cite: { i: number; locator?: string; prefix?: string; suppress?: boolean }[] }[] = [
	{ text: "First claim", cite: [{ i: 0 }] },
	{ text: " and a second claim", cite: [{ i: 1 }, { i: 2 }] },
	{ text: " with a page", cite: [{ i: 0, locator: "12", prefix: "see " }] },
	{ text: " as the WHO says", cite: [{ i: 3, suppress: true }] },
	{ text: " about infection", cite: [{ i: 4 }] },
	{ text: " and again", cite: [{ i: 4 }] },
	{ text: " and last", cite: [{ i: 5 }, { i: 0 }] },
];

// ---------------------------------------------------------------- runs: text with formatting

type Fmt = { i: boolean; b: boolean; sc: boolean; sup: boolean; sub: boolean };
type Run = Fmt & { t: string };
const NOFMT: Fmt = { i: false, b: false, sc: false, sup: false, sub: false };

/** Collapse whitespace (tabs, no-break spaces, line ends) and merge runs with the same formatting. */
function canon(runs: Run[]): Run[] {
	// first join neighbours with the same formatting, so a space is judged by the run it really sits in: "<i>T</i> <a>url</a>"
	// gives one plain " url" run (as the add-in writes it), not a lone space that would join the italic title
	const joined: Run[] = [];
	for (const r of runs) {
		const l = joined[joined.length - 1];
		if (l && sameFmt(l, r)) l.t += r.t;
		else joined.push({ ...r });
	}
	const out: Run[] = [];
	for (const r of joined) {
		const t = r.t.replace(/[\s   ]+/g, " ");
		if (!t) continue;
		const l = out[out.length - 1];
		// whitespace takes no visible formatting, so it joins whatever is next to it
		if (l && (sameFmt(l, r) || !t.trim() || !l.t.trim())) {
			if (!l.t.trim() && t.trim()) Object.assign(l, fmtOf(r));
			l.t += t;
		} else out.push({ ...r, t });
	}
	for (const r of out) r.t = r.t.replace(/ {2,}/g, " ");
	if (out[0]) out[0].t = out[0].t.replace(/^ /, "");
	const last = out[out.length - 1];
	if (last) last.t = last.t.replace(/ $/, "");
	return out.filter((r) => r.t);
}
const fmtOf = (r: Fmt): Fmt => ({ i: r.i, b: r.b, sc: r.sc, sup: r.sup, sub: r.sub });
const sameFmt = (a: Fmt, b: Fmt) => a.i === b.i && a.b === b.b && a.sc === b.sc && a.sup === b.sup && a.sub === b.sub;
const plain = (runs: Run[]) => runs.map((r) => r.t).join("");
/** The spaces an entry ends with, as Word stores them. */
const trailingSpace = (runs: Run[]): string => /[ \u00a0]*$/.exec(plain(runs))![0];
/** Runs as text with the formatting marked: _italic_, *bold*, ^super^, ,sub, and [SMALL CAPS]. */
function show(runs: Run[]): string {
	return runs
		.map((r) => {
			let t = r.t;
			if (r.sc) t = `[${t}]`;
			if (r.sup) t = `^${t}^`;
			if (r.sub) t = `,${t},`;
			if (r.b) t = `*${t}*`;
			if (r.i) t = `_${t}_`;
			return t;
		})
		.join("");
}

const ENT: Record<string, string> = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " " };
const unescape = (s: string) =>
	s.replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (m, e: string) =>
		e[0] === "#" ? String.fromCodePoint(e[1] === "x" || e[1] === "X" ? parseInt(e.slice(2), 16) : parseInt(e.slice(1), 10)) : (ENT[e] ?? m),
	);

/** citeproc-js HTML -> runs. Written here rather than reusing the add-in's converter, so a converter bug shows up. */
function htmlRuns(html: string): Run[] {
	const out: Run[] = [];
	const stack: Partial<Fmt>[] = [];
	const cur = (): Fmt => stack.reduce<Fmt>((f, s) => ({ ...f, ...s }), { ...NOFMT });
	const re = /<(\/?)([a-z]+)([^>]*)>|([^<]+)/gi;
	for (let m: RegExpExecArray | null; (m = re.exec(html));) {
		if (m[4] !== undefined) {
			out.push({ ...cur(), t: unescape(m[4]) });
			continue;
		}
		const [, close, tag, attrs] = m as unknown as [string, string, string, string];
		const t = tag.toLowerCase();
		if (t === "br") {
			out.push({ ...cur(), t: " " });
			continue;
		}
		if (close) {
			if (t === "div") out.push({ ...cur(), t: " " });
			stack.pop();
			continue;
		}
		const style = /style="([^"]*)"/i.exec(attrs)?.[1] ?? "";
		const f: Partial<Fmt> = {};
		if (t === "i" || t === "em") f.i = true;
		if (t === "b" || t === "strong") f.b = true;
		if (t === "sup") f.sup = true;
		if (t === "sub") f.sub = true;
		if (/font-style:\s*italic/i.test(style)) f.i = true;
		if (/font-style:\s*normal/i.test(style)) f.i = false;
		if (/font-weight:\s*bold/i.test(style)) f.b = true;
		if (/font-weight:\s*normal/i.test(style)) f.b = false;
		if (/font-variant:\s*small-caps/i.test(style)) f.sc = true;
		if (/font-variant:\s*normal/i.test(style)) f.sc = false;
		if (/vertical-align:\s*sup/i.test(style)) f.sup = true;
		if (/vertical-align:\s*sub/i.test(style)) f.sub = true;
		if (/vertical-align:\s*baseline/i.test(style)) f.sup = f.sub = false;
		stack.push(f);
	}
	return out;
}

// ---------------------------------------------------------------- reading the document as Word stores it

type WordField = { story: "main" | "fn" | "en"; code: string; runs: Run[] };

function partXml(pkg: string, name: string): string {
	const m = new RegExp(`<pkg:part[^>]*pkg:name="${name.replace(/\//g, "\\/")}"[^>]*>[\\s\\S]*?<pkg:xmlData>([\\s\\S]*?)<\\/pkg:xmlData>`).exec(pkg);
	return m?.[1] ?? "";
}

function flag(rpr: string, tag: string): boolean {
	const m = new RegExp(`<w:${tag}(?:\\s+w:val="([^"]*)")?\\s*/>`).exec(rpr);
	return !!m && !/^(0|false|off|none)$/i.test(m[1] ?? "");
}

/** Every field of one story, with its code and the runs of its result (paragraph breaks inside the result become "\n"). */
function fieldsOf(xml: string, story: WordField["story"]): WordField[] {
	const out: WordField[] = [];
	// open fields, innermost last; only the outermost one collects its result
	const stack: { code: string; inResult: boolean; runs: Run[] }[] = [];
	const re = /<w:r\b[^>]*>([\s\S]*?)<\/w:r>|<w:r\b[^>]*\/>|<\/w:p>/g;
	for (let m: RegExpExecArray | null; (m = re.exec(xml));) {
		if (m[0] === "</w:p>") {
			if (stack.length && stack[0]!.inResult) stack[0]!.runs.push({ ...NOFMT, t: "\n" });
			continue;
		}
		const body = m[1] ?? "";
		const fc = /<w:fldChar\b[^>]*w:fldCharType="(begin|separate|end)"/.exec(body)?.[1];
		if (fc === "begin") {
			stack.push({ code: "", inResult: false, runs: [] });
			continue;
		}
		if (fc === "separate") {
			if (stack.length) stack[stack.length - 1]!.inResult = true;
			continue;
		}
		if (fc === "end") {
			const f = stack.pop();
			if (f && stack.length === 0) out.push({ story, code: unescape(f.code), runs: f.runs });
			continue;
		}
		if (!stack.length) continue;
		const top = stack[stack.length - 1]!;
		if (!top.inResult) {
			for (const it of body.matchAll(/<w:instrText\b[^>]*>([\s\S]*?)<\/w:instrText>/g)) top.code += it[1];
			continue;
		}
		// result text of a nested field (a hyperlink in a bibliography) belongs to the outer one
		if (stack.some((s) => !s.inResult)) continue;
		const rpr = /<w:rPr>([\s\S]*?)<\/w:rPr>/.exec(body)?.[1] ?? "";
		const va = /<w:vertAlign\s+w:val="([^"]+)"/.exec(rpr)?.[1];
		const fmt: Fmt = { i: flag(rpr, "i"), b: flag(rpr, "b"), sc: flag(rpr, "smallCaps"), sup: va === "superscript", sub: va === "subscript" };
		for (const piece of body.matchAll(/<w:t\b[^>]*>([\s\S]*?)<\/w:t>|<w:t\b[^>]*\/>|<w:tab\/>|<w:br\/>|<w:noBreakHyphen\/>/g)) {
			const t = piece[0].startsWith("<w:tab") ? "\t" : piece[0].startsWith("<w:br") ? " " : piece[0].startsWith("<w:noBreakHyphen") ? "‑" : unescape(piece[1] ?? "");
			stack[0]!.runs.push({ ...fmt, t });
		}
	}
	return out;
}

function wordFields(pkg: string): WordField[] {
	return [
		...fieldsOf(partXml(pkg, "/word/document.xml"), "main"),
		...fieldsOf(partXml(pkg, "/word/footnotes.xml"), "fn"),
		...fieldsOf(partXml(pkg, "/word/endnotes.xml"), "en"),
	];
}

// ---------------------------------------------------------------- Zotero's formatter, set up as Zotero sets it up

async function zoteroReference(
	styleXml: string,
	locales: Map<string, string>,
	cslItems: Map<string, any>,
	clusters: { citationID: string; noteIndex: number; items: any[] }[],
): Promise<{ citations: Map<string, Run[]>; bibliography: Run[][]; trailing: string[]; params: Record<string, unknown> | null }> {
	// Reference citeproc-js oracle (optional; set ZN_CITEPROC_JS or keep a local copy)
	const candidates = [
		process.env.ZN_CITEPROC_JS,
		join(ROOT, "gpui-rs", "assets", "vendor", "citeproc", "citeproc_commonjs.js"),
		join(ROOT, "core", "node_modules", "citeproc", "citeproc_commonjs.js"),
	].filter((p): p is string => !!p && existsSync(p));
	if (!candidates.length) {
		throw new Error("citeproc_commonjs.js not found; set ZN_CITEPROC_JS to run word-e2e-identical reference comparison");
	}
	const mod = await import(candidates[0]!);
	const CSL = mod.default ?? mod;
	// the locale the style asks for (citeproc-js uses a style's default-locale over the requested one), as Zotero has them all
	const sys = {
		retrieveLocale: (lang: string) => locales.get(lang) ?? locales.get("en-US")!,
		retrieveItem: (id: string) => cslItems.get(id),
		// Zotero sets this for APA and a few styles like it: subtitles begin with a capital
		uppercase_subtitles: /<id>[^<]*\/(apa|academy-of-management)(-[^<\/]*)?<\/id>|<id>[^<]*\/freshwater-science[^<\/]*<\/id>/.test(styleXml),
	};
	const engine = new CSL.Engine(sys, styleXml, "en-US", false);
	engine.setOutputFormat("html");
	// what Zotero.Style.getCiteProc sets
	engine.opt.development_extensions.wrap_url_and_doi = true;
	engine.opt.development_extensions.parse_names = false;
	const latest = new Map<string, string>();
	const pre: [string, number][] = [];
	for (const c of clusters) {
		const [, changed] = engine.processCitationCluster(
			{ citationID: c.citationID, citationItems: c.items, properties: { noteIndex: c.noteIndex } },
			pre.slice(),
			[],
		);
		for (const [, html, cid] of changed) latest.set(cid, html);
		pre.push([c.citationID, c.noteIndex]);
	}
	const citations = new Map([...latest].map(([k, v]) => [k, canon(htmlRuns(v))]));
	const bib = /<bibliography[\s>]/.test(styleXml) ? engine.makeBibliography() : null;
	const bibliography = bib ? (bib[1] as string[]).map((h) => canon(htmlRuns(h))) : [];
	// What Zotero writes after an entry's last character. Its RTF ends an entry with "\r\n" and keeps the space a style ends
	// with after it ("...1321.\r\n "); a style that ends an entry inside its text keeps the space before the "\r\n".
	let trailing: string[] = [];
	if (bib) {
		engine.setOutputFormat("rtf");
		trailing = (engine.makeBibliography()[1] as string[]).map((e) => {
			const m = /( *)(?:\r\n)?( *)$/.exec(e)!;
			return m[1]! + m[2]!;
		});
	}
	return { citations, bibliography, trailing, params: bib ? bib[0] : null };
}

// ---------------------------------------------------------------- the test

type Row = { style: string; what: string; word: string; zotero: string; same: boolean };

type IdenticalWorker = {
	id: number;
	h: WordHarnessHost;
	app: App;
	picks: Pick[];
	cslItems: Map<string, Record<string, unknown>>;
};

d("real Word shows exactly what Zotero's formatter produces", () => {
	let tmp = "";
	let templateDb = "";
	let templateCache = "";
	const locales = new Map<string, string>();
	const rowsByStyle = new Map<string, Row[]>();

	const allWorkers = new Set<IdenticalWorker>();
	const idleWorkers: IdenticalWorker[] = [];
	const waiters: ((worker: IdenticalWorker | null) => void)[] = [];
	let createdCount = 0;
	let nextWorkerId = 0;
	let firstWordGate: PromiseWithResolvers<void> | null = null;

	async function createWorker(): Promise<IdenticalWorker> {
		const id = nextWorkerId++;
		const isFirst = id === 0;
		if (isFirst) {
			firstWordGate = Promise.withResolvers<void>();
		} else if (firstWordGate) {
			// Wait until worker 0 passes the "no user Word open" check before starting sibling Word processes.
			await firstWordGate.promise;
		}

		const workDir = join(tmp, `worker-${id}`);
		const dbPath = join(workDir, "lib.sqlite");
		const cache = join(workDir, "cache");
		const settings = join(workDir, "settings.json");
		mkdirSync(workDir, { recursive: true });
		cpSync(templateDb, dbPath);
		cpSync(templateCache, cache, { recursive: true });
		writeFileSync(settings, JSON.stringify({ dbPath }));

		const allowOtherWord = !isFirst || process.env.ZN_HARNESS_ALLOW_OTHER_WORD === "1";
		let h: WordHarnessHost | null = null;
		try {
			h = await WordHarnessHost.start({ db: dbPath, settings, cache, workDir, allowOtherWord });
			await h.startWord({ allowOtherWord });
			if (isFirst) firstWordGate?.resolve();
			const app = new App(h);
			await app.init();
			// which of Zinc's formatters the add-in uses (default: the add-in's own default)
			const engine = process.env.ZN_CITE_ENGINE;
			if (engine === "citeproc-js" || engine === "citeproc-rs") app.engine = engine;
			const picks: Pick[] = [];
			const cslItems = new Map<string, Record<string, unknown>>();
			for (const it of ITEMS) {
				const p = (await app.pickFromKey(it.key))!;
				picks.push(p);
				// the same CSL item the add-in builds from the library item (Zotero's item -> CSL conversion), so only the
				// formatting and the way it reaches Word are compared
				cslItems.set(it.key, { ...p.csl, id: it.key });
			}
			const worker: IdenticalWorker = { id, h, app, picks, cslItems };
			allWorkers.add(worker);
			return worker;
		} catch (err) {
			if (isFirst) firstWordGate?.reject(err);
			if (h) await h.stop();
			throw err;
		}
	}

	async function acquireWorker(): Promise<IdenticalWorker> {
		for (; ;) {
			const idle = idleWorkers.pop();
			if (idle) return idle;
			if (createdCount < WORKER_COUNT) {
				createdCount++;
				try {
					return await createWorker();
				} catch (err) {
					createdCount--;
					const next = waiters.shift();
					if (next) next(null);
					throw err;
				}
			}
			const { promise, resolve } = Promise.withResolvers<IdenticalWorker | null>();
			waiters.push(resolve);
			const w = await promise;
			if (w) return w;
		}
	}

	async function releaseWorker(worker: IdenticalWorker, healthy: boolean): Promise<void> {
		if (!healthy) {
			allWorkers.delete(worker);
			createdCount = Math.max(0, createdCount - 1);
			try {
				await worker.h.stop();
			} catch { }
			const next = waiters.shift();
			if (next) next(null);
			return;
		}
		const next = waiters.shift();
		if (next) next(worker);
		else idleWorkers.push(worker);
	}

	async function withWorker<T>(fn: (worker: IdenticalWorker) => Promise<T>): Promise<T> {
		const worker = await acquireWorker();
		let healthy = true;
		try {
			await worker.h.call("h.newDoc");
			try {
				return await fn(worker);
			} finally {
				try {
					await worker.h.call("h.close");
				} catch {
					healthy = false;
				}
			}
		} finally {
			await releaseWorker(worker, healthy);
		}
	}

	beforeAll(async () => {
		if (!existsSync(HARNESS_EXE)) throw new Error("build the harness first: pwsh word/build.ps1 -Harness");
		tmp = mkdtempSync(join(tmpdir(), "zn-word-iden-"));
		templateDb = join(tmp, "template-lib.sqlite");
		buildTestLibrary(templateDb, { items: ITEMS as LibraryItem[] });
		templateCache = join(tmp, "template-cache");
		mkdirSync(join(templateCache, "styles"), { recursive: true });
		mkdirSync(join(templateCache, "locales"), { recursive: true });
		for (const s of STYLES) cpSync(s.file, join(templateCache, "styles", `${s.id}.csl`));
		// US and British English (OSCOLA asks for en-GB)
		for (const [lang, file] of [
			["en-US", join(CORE_FIX, "locales-en-US.xml")],
			["en-GB", join(ROOT, "website", "word-demo", "locales", "locales-en-GB.xml")],
		] as const) {
			cpSync(file, join(templateCache, "locales", `locales-${lang}.xml`));
			locales.set(lang, readFileSync(file, "utf8"));
		}
	}, 60_000);

	afterAll(async () => {
		const workers = [...allWorkers];
		allWorkers.clear();
		idleWorkers.length = 0;
		await Promise.allSettled(workers.map((w) => w.h.stop()));

		const rows = STYLES.flatMap((s) => rowsByStyle.get(s.id) ?? []);
		const path = process.env.ZN_WORD_IDENTICAL_REPORT;
		if (path && rows.length) {
			const esc = (s: string) => s.replace(/\|/g, "\\|").replace(/\n/g, " ⏎ ");
			const lines = [
				"| Style | Where | Same | In Word | Zotero's formatter |",
				"|---|---|---|---|---|",
				...rows.map((r) => `| ${r.style} | ${r.what} | ${r.same ? "yes" : "**NO**"} | ${esc(r.word)} | ${esc(r.zotero)} |`),
			];
			writeFileSync(path, lines.join("\n") + "\n");
		}
		try {
			if (tmp) rmSync(tmp, { recursive: true, force: true });
		} catch { }
	}, 90_000);

	for (const style of RUN_ORDER) {
		test.concurrent(`${style.id}: every citation and bibliography entry in Word matches Zotero's formatter`, async () => {
			const captured = await withWorker(async ({ h, app, picks, cslItems }) => {
				await app.setStyle(style.id, "en-US");
				for (const part of DOC) {
					await h.call("h.type", { text: part.text });
					await app.insertCitation(
						part.cite.map((c) => ({
							...picks[c.i]!,
							locator: c.locator ?? "",
							label: "page",
							prefix: c.prefix ?? "",
							suppressAuthor: !!c.suppress,
						})),
					);
					await h.call("h.cursorEnd");
				}
				await h.call("h.type", { text: " End." });
				await h.call("h.para");
				await app.insertBibliography();
				await app.refreshAll();

				// what the document holds: the clusters in document order, as the field codes store them
				const fields = await app.readFields();
				const clusters: { citationID: string; noteIndex: number; items: Record<string, unknown>[] }[] = [];
				for (const f of fields) {
					if (f.parsed?.kind !== "item") continue;
					const data: CitationData = f.parsed.data;
					clusters.push({
						citationID: data.citationID,
						noteIndex: Number(data.properties?.noteIndex ?? 0),
						items: data.citationItems.map((ci) => {
							const { id: _id, uris: _u, uri: _uri, itemData: _d, ...rest } = ci as Record<string, unknown>;
							return { ...rest, id: keysOfCitationItem(ci)[0]! };
						}),
					});
				}
				const pkg = (await h.call<{ xml: string }>("h.docXml")).xml;
				// h.docXml is the main story's content; notes come with it as their own parts
				const inWord = wordFields(pkg);
				const hasBibl = inWord.some((wf) => parseFieldCode(wf.code)?.kind === "bibl");
				const layout = hasBibl ? await h.call<{ firstLineIndent: number; leftIndent: number }>("h.biblStyle") : null;
				return { clusters, inWord, layout, cslItems };
			});

			expect(captured.clusters.length).toBe(DOC.length);
			const styleXml = readFileSync(style.file, "utf8");
			const ref = await zoteroReference(styleXml, locales, captured.cslItems, captured.clusters);

			const styleRows: Row[] = [];
			const failures: string[] = [];
			let n = 0;
			for (const wf of captured.inWord) {
				const p = parseFieldCode(wf.code);
				if (p?.kind === "item") {
					n++;
					const want = ref.citations.get(p.data.citationID) ?? [];
					const got = canon(wf.runs);
					const same = show(got) === show(want);
					styleRows.push({ style: style.id, what: `citation ${n} (${wf.story})`, word: show(got), zotero: show(want), same });
					if (!same) failures.push(`citation ${n}: Word "${show(got)}" / Zotero "${show(want)}"`);
				} else if (p?.kind === "bibl") {
					// one paragraph per entry
					const entries: Run[][] = [[]];
					for (const r of wf.runs) {
						if (r.t === "\n") entries.push([]);
						else entries[entries.length - 1]!.push(r);
					}
					const nonEmpty = entries.filter((e) => canon(e).length);
					const got = nonEmpty.map(canon);
					const gotTrailing = nonEmpty.map(trailingSpace);
					const max = Math.max(got.length, ref.bibliography.length);
					for (let i = 0; i < max; i++) {
						const g = got[i] ?? [];
						const w = ref.bibliography[i] ?? [];
						const same = show(g) === show(w);
						styleRows.push({ style: style.id, what: `bibliography ${i + 1}`, word: show(g), zotero: show(w), same });
						if (!same) failures.push(`bibliography ${i + 1}: Word "${show(g)}" / Zotero "${show(w)}"`);
						// canon() collapses whitespace and trims the ends: the space a style ends an entry with ("...1321. ") is
						// compared as it is, so a missing or extra one shows
						const gt = JSON.stringify(gotTrailing[i] ?? "");
						const wt = JSON.stringify(ref.trailing[i] ?? "");
						styleRows.push({ style: style.id, what: `bibliography ${i + 1} trailing whitespace`, word: gt, zotero: wt, same: gt === wt });
						if (gt !== wt) failures.push(`bibliography ${i + 1} trailing whitespace: Word ${gt} / Zotero ${wt}`);
					}
					// the bibliography's paragraph layout follows the style, as Zotero lays it out: a hanging indent when the
					// style asks for one, and also for numbered lists (second-field-align), where the text lines up after the
					// number
					if (ref.params && captured.layout) {
						const hanging = captured.layout.firstLineIndent < 0 && captured.layout.leftIndent > 0;
						const wantHanging = !!ref.params.hangingindent || !!ref.params["second-field-align"];
						styleRows.push({
							style: style.id,
							what: "bibliography hanging indent",
							word: String(hanging),
							zotero: String(wantHanging),
							same: hanging === wantHanging,
						});
						if (hanging !== wantHanging) failures.push(`hanging indent: Word ${hanging} / Zotero ${wantHanging}`);
					}
				}
			}
			rowsByStyle.set(style.id, styleRows);
			expect(n).toBe(DOC.length);
			expect(ref.bibliography.length).toBeGreaterThan(0);
			expect(failures).toEqual([]);
			// plain-text sanity: nothing came out empty
			for (const r of styleRows) expect(r.word.length).toBeGreaterThan(0);
			void plain;
		}, 600_000);
	}
});
