// How long Word actions take with each of Zinc's formatters (citeproc-js, citeproc-rs), in a private INVISIBLE Word.
//
// For each style a 200-citation document (120 items, some sharing a surname and year so author-date styles must tell
// them apart) is cached under word/sidebar/test/fixtures/ (built once when missing or when ZN_WORD_REBUILD_FIXTURES=1),
// opened from a scratch copy, and then for each formatter:
//   - open + refresh: a new sidebar opens the saved document and refreshes it (the formatter reads the whole document);
//   - change style:   switch to the other style and back (every citation and the bibliography rewritten in Word);
//   - insert:         one more citation at the start of the document (renumbers every later one in numbered styles).
// Each time is split into the formatter's share (the requests to Zinc) and the rest (Word reading and writing fields).
//
// Off by default. Needs a running test Zinc (an empty in-memory library, never the user's):
//   cargo run --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --features zn-cite-runtime/v8 --bin zinc-cite-api
// then, from word/sidebar:
//   ZN_WORD_E2E=1 ZN_CITE_API=http://127.0.0.1:<port> bun test test/word-e2e-timing.test.ts
// ZN_WORD_REBUILD_FIXTURES=1 rebuilds the cached 200-citation .docx fixtures.
// ZN_WORD_TIMING_REPORT=<path> writes the table as Markdown.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { cpSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { App, type Pick } from "../src/app";
import type { CiteEngineName } from "../src/cite-client";
import { HARNESS_EXE, WordHarnessHost } from "./word-e2e-harness";
const ENABLED = process.env.ZN_WORD_E2E === "1" && !!process.env.ZN_CITE_API;
const d = ENABLED ? describe : describe.skip;
const ROOT = join(import.meta.dir, "..", "..", "..");
const CORE = join(ROOT, "core");
const FIX = join(CORE, "test", "cite", "fixtures");
const N_ITEMS = 120;
const N_CITES = Number(process.env.ZN_WORD_TIMING_CITES || 200);
const ENGINES: CiteEngineName[] = ["citeproc-js", "citeproc-rs"];
const STYLES = ["apa", "vancouver"];
const FIXTURE_DIR = join(import.meta.dir, "fixtures");
const REBUILD_FIXTURES = process.env.ZN_WORD_REBUILD_FIXTURES === "1";
const TIMING_LIBRARY_KEY = "znTimingLib01";

// a small deterministic random source, so every run builds the same documents
function rng(seed: number) {
	return () => {
		seed = (seed * 1103515245 + 12345) & 0x7fffffff;
		return seed / 0x7fffffff;
	};
}

const SURNAMES = ["Smith", "Jones", "Patel", "Nguyen", "Müller", "García", "Kim", "Brown", "Chen", "Okafor", "Rossi", "Lee"];
const GIVEN = ["Anna", "Ben", "Chloe", "David", "Esra", "Farah", "George", "Hana", "Ivan", "Jia"];

type Row = { style: string; engine: string; action: string; total: number; formatter: number; word: number; requests: number };

d("Word timings with each formatter", () => {
	let tmp = "";
	let dbPath = "";
	let cache = "";
	const rows: Row[] = [];

	beforeAll(async () => {
		if (!existsSync(HARNESS_EXE)) throw new Error("build the harness first: pwsh word/build.ps1 -Harness");
		const { openDb } = await import(join(CORE, "src", "db.ts"));
		const { rebuildSearchIndex } = await import(join(CORE, "src", "search.ts"));
		const { insertItem } = await import(join(CORE, "test", "fixture.ts"));
		tmp = mkdtempSync(join(tmpdir(), "zn-word-time-"));
		dbPath = join(tmp, "lib.sqlite");
		const db = openDb(dbPath);
		// Fixed library_key so citation item URIs in cached .docx fixtures match across runs.
		db.query("INSERT OR REPLACE INTO meta(name, value) VALUES('library_key', ?)").run(TIMING_LIBRARY_KEY);
		const r = rng(7);
		for (let i = 0; i < N_ITEMS; i++) {
			const n = 1 + Math.floor(r() * 4);
			const creators = Array.from({ length: n }, () => ({
				creatorType: "author",
				firstName: GIVEN[Math.floor(r() * GIVEN.length)],
				lastName: SURNAMES[Math.floor(r() * SURNAMES.length)],
			}));
			insertItem(db, {
				key: "TIME" + String(i).padStart(4, "0"),
				itemType: "journalArticle",
				title: `Outcomes after transplantation, study ${i}`,
				creators,
				date: String(2015 + Math.floor(r() * 8)),
				publicationTitle: "Journal of Transplant Research",
				volume: String(10 + (i % 20)),
				pages: `${100 + i}-${110 + i}`,
			});
		}
		rebuildSearchIndex(db);
		db.close();
		cache = join(tmp, "cache");
		mkdirSync(join(cache, "styles"), { recursive: true });
		mkdirSync(join(cache, "locales"), { recursive: true });
		for (const s of STYLES) cpSync(join(FIX, `${s}.csl`), join(cache, "styles", `${s}.csl`));
		cpSync(join(FIX, "locales-en-US.xml"), join(cache, "locales", "locales-en-US.xml"));
		writeFileSync(join(tmp, "settings.json"), JSON.stringify({ dbPath }));
	}, 60_000);

	afterAll(() => {
		const path = process.env.ZN_WORD_TIMING_REPORT;
		if (path && rows.length) {
			const s = (ms: number) => (ms >= 1000 ? `${(ms / 1000).toFixed(1)} s` : `${Math.round(ms)} ms`);
			const lines = [
				`${N_CITES} citations, ${N_ITEMS} items, invisible Word.`,
				"",
				"| Style | Action | Formatter | Total | Formatting (Zinc) | Word | Requests |",
				"|---|---|---|--:|--:|--:|--:|",
				...rows.map((r) => `| ${r.style} | ${r.action} | ${r.engine} | ${s(r.total)} | ${s(r.formatter)} | ${s(r.word)} | ${r.requests} |`),
			];
			writeFileSync(path, lines.join("\n") + "\n");
		}
		console.log(rows.map((r) => `${r.style}\t${r.action}\t${r.engine}\t${Math.round(r.total)}\t${Math.round(r.formatter)}`).join("\n"));
		try {
			if (tmp) rmSync(tmp, { recursive: true, force: true });
		} catch { }
	});

	/** A sidebar on its own harness whose requests to Zinc are timed. */
	async function sidebar(engine: CiteEngineName | undefined, tag: string) {
		const h = await WordHarnessHost.start({
			db: dbPath,
			settings: join(tmp, "settings.json"),
			cache,
			workDir: join(tmp, tag),
		});
		await h.startWord();
		const app = new App(h);
		await app.init();
		app.engine = engine;
		const meter = { ms: 0, n: 0 };
		const send = app.cite;
		(app as { cite: typeof send }).cite = async (action, body) => {
			const t = performance.now();
			try {
				return await send(action, body);
			} finally {
				meter.ms += performance.now() - t;
				meter.n++;
			}
		};
		return { h, app, meter };
	}

	async function timed(meter: { ms: number; n: number }, f: () => Promise<unknown>) {
		meter.ms = 0;
		meter.n = 0;
		const t = performance.now();
		await f();
		const total = performance.now() - t;
		return { total, formatter: meter.ms, word: total - meter.ms, requests: meter.n };
	}

	for (const style of STYLES) {
		const other = STYLES.find((s) => s !== style)!;
		test(`${style}: open + refresh, change style and insert, with each formatter`, async () => {
			// Reuse the cached 200-citation fixture when present; build once (into a temp file first) when missing or requested.
			const docPath =
				N_CITES === 200 ? join(FIXTURE_DIR, `timing-${style}-200.docx`) : join(tmp, `${style}-${N_CITES}.docx`);
			if (REBUILD_FIXTURES || !existsSync(docPath)) {
				const buildPath = join(tmp, `build-${style}.docx`);
				const { h, app } = await sidebar(undefined, `build-${style}`);
				try {
					await h.call("h.newDoc");
					await app.setStyle(style, "en-US");
					const r = rng(11);
					const picks = new Map<number, Pick>();
					const pick = async (i: number) => {
						let p = picks.get(i);
						if (!p) picks.set(i, (p = (await app.pickFromKey("TIME" + String(i).padStart(4, "0")))!));
						return p;
					};
					for (let c = 0; c < N_CITES; c++) {
						await h.call("h.type", { text: ` Claim ${c}` });
						const n = 1 + Math.floor(r() * 3);
						const ps: Pick[] = [];
						for (let k = 0; k < n; k++) ps.push(await pick(Math.floor(r() * N_ITEMS)));
						await app.insertCitation([...new Map(ps.map((p) => [p.key, p])).values()]);
						await h.call("h.cursorEnd");
					}
					await h.call("h.para");
					await app.insertBibliography();
					await h.call("h.saveAs", { path: buildPath });
					await h.call("h.close");
				} finally {
					await h.stop();
				}
				if (N_CITES === 200) mkdirSync(FIXTURE_DIR, { recursive: true });
				cpSync(buildPath, docPath);
			}

			for (const engine of ENGINES) {
				const runDoc = join(tmp, `run-${style}-${engine}.docx`);
				cpSync(docPath, runDoc);
				const { h, app, meter } = await sidebar(engine, `run-${style}-${engine}`);
				try {
					// untimed: Zinc loads each style once per formatter and keeps it, as the running app does all day, so
					// both formatters start the timings with both styles loaded
					const item = (await app.pickFromKey("TIME0001"))!;
					for (const s of STYLES) {
						const fmt = await app.formatter(s, "en-US");
						await fmt.format([{ citationID: "warm", noteIndex: 0, items: [{ id: item.cslId }] }], new Map([[item.cslId, item.csl]]), [], true);
					}
					await h.call("h.open", { path: runDoc });
					const open = await timed(meter, () => app.refreshAll());
					rows.push({ style, engine, action: "open + refresh", ...open });
					const change = await timed(meter, async () => {
						await app.setStyle(other, "en-US");
						await app.setStyle(style, "en-US");
					});
					rows.push({ style, engine, action: `change style (to ${other} and back)`, ...change });
					await h.call("h.cursor", { start: 0 });
					const p = (await app.pickFromKey("TIME0003"))!;
					const ins = await timed(meter, () => app.insertCitation([p]));
					rows.push({ style, engine, action: "insert one citation at the start", ...ins });
					const after = (await app.readFields()).filter((f) => f.kind === "item");
					expect(after.length).toBe(N_CITES + 1);
					// the new citation is formatted, not left as the "…" placeholder
					expect(after.filter((f) => f.text.trim() === "…").map((f) => f.code.slice(0, 80))).toEqual([]);
					await h.call("h.close");
				} finally {
					await h.stop();
				}
			}
		}, 3_600_000);
	}
});
