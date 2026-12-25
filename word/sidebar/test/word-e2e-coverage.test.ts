// End-to-end against a private INVISIBLE Word (see word-e2e.test.ts / word-track.test.ts): the scenarios the fakes cannot prove.
//   - the user's own tracked revisions (a tracked deletion, a tracked insertion) survive a refresh: nothing accepted or rejected
//   - a footnote citation inserted and refreshed with Track Changes on leaves only the user's insertion as a revision
//   - ibid./subsequent notes in real footnotes, then footnotes -> endnotes with Track Changes on
//   - a document whose field codes are in the shape Zotero's Word plugin writes (MERGEFORMAT, schema, Zotero ids) is read and refreshed
//   - author-year disambiguation (2021a/2021b) in real field results
//   - citations inside a Word table: document-order discovery and numbering (body, cells, after table, bibliography), and Track Changes in a cell
//   - an insert, a new bibliography, a split and a delete read the document once when nothing else changed it (text, table cell, notes), and again when something did
// Off by default (it starts WINWORD.EXE and shows nothing on screen, but needs Word installed). Run with:
//   ZN_WORD_E2E=1 bun test test/word-e2e-coverage.test.ts          (from word/sidebar; build the harness first: pwsh word/build.ps1 -Harness)
// With the user's own Word open, also set ZN_HARNESS_ALLOW_OTHER_WORD=1 (the harness then starts a second private Word).
// Builds a synthetic library in a temp folder; never touches data/library.sqlite.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { cpSync, existsSync, mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { App, type Pick } from "../src/app";
import { parseFieldCode, uriToKey } from "../src/fields";
import { HARNESS_EXE, HarnessHost } from "./harness-host";
import { buildTestLibrary } from "./test-library";

const ENABLED = process.env.ZN_WORD_E2E === "1";
const FIX = join(import.meta.dir, "..", "..", "shared", "fixtures", "cite");
const d = ENABLED ? describe : describe.skip;
const key = (i: number) => "ITEM" + String(i).padStart(4, "0");

const IBID_NOTE = `<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0" default-locale="en-US"><info><title>Ibid note</title><id>http://www.zotero.org/styles/ibidnote</id><link href="http://www.zotero.org/styles/ibidnote" rel="self"/><updated>2020-01-01T00:00:00+00:00</updated></info>
<citation><layout suffix="." delimiter="; "><choose>
<if position="ibid"><text term="ibid"/></if>
<else-if position="subsequent"><group delimiter=", "><names variable="author"><name form="short"/></names><text variable="title" form="short"/></group></else-if>
<else><group delimiter=", "><names variable="author"><name form="short"/></names><text variable="title" font-style="italic"/></group></else>
</choose></layout></citation>
<bibliography><layout suffix="."><text variable="title"/></layout></bibliography></style>`;

type Revision = { type: number; text: string };

d("coverage scenarios in an invisible Word", () => {
	let h: HarnessHost;
	let app: App;
	const picks: Pick[] = [];

	beforeAll(async () => {
		if (!existsSync(HARNESS_EXE)) throw new Error("build the harness first: pwsh word/build.ps1 -Harness");
		const tmp = mkdtempSync(join(tmpdir(), "zn-word-cov-"));
		const dbPath = join(tmp, "lib.sqlite");
		buildTestLibrary(dbPath, {
			items: [
				...Array.from({ length: 6 }, (_, k) => ({
					key: key(k + 1),
					itemType: "journalArticle",
					title: `Liver transplantation outcomes study number ${k + 1}`,
					creators: [{ creatorType: "author", firstName: "Ann", lastName: "Author" + (k + 1) }],
					date: String(1991 + k),
					publicationTitle: "Journal of Hepatology",
				})),
				// two items by the same author in the same year: APA must disambiguate them (2020a / 2020b)
				...[7, 8].map((i) => ({
					key: key(i),
					itemType: "journalArticle",
					title: `Graft survival study ${i === 7 ? "alpha" : "beta"}`,
					creators: [{ creatorType: "author", firstName: "Sam", lastName: "Same" }],
					date: "2020",
					publicationTitle: "Journal of Hepatology",
				})),
			],
		});
		const cache = join(tmp, "cache");
		mkdirSync(join(cache, "styles"), { recursive: true });
		mkdirSync(join(cache, "locales"), { recursive: true });
		for (const s of ["vancouver.csl", "apa.csl"]) cpSync(join(FIX, s), join(cache, "styles", s));
		cpSync(join(FIX, "locales-en-US.xml"), join(cache, "locales", "locales-en-US.xml"));
		writeFileSync(join(cache, "styles", "ibidnote.csl"), IBID_NOTE);
		writeFileSync(join(tmp, "settings.json"), JSON.stringify({ dbPath }));
		h = await HarnessHost.start({ db: dbPath, settings: join(tmp, "settings.json"), cache });
		await h.call("h.start");
		app = new App(h);
		await app.init();
		for (let i = 1; i <= 8; i++) picks.push((await app.pickFromKey(key(i)))!);
	}, 90_000);

	afterAll(async () => {
		await h?.stop();
	}, 60_000);

	const revisions = () => h.call<Revision[]>("h.revisions");
	const texts = async () => (await app.readFields()).filter((f) => f.kind === "item").map((f) => f.text);

	test("a tracked deletion and a tracked insertion by the user are still pending revisions after a refresh", async () => {
		await h.call("h.newDoc");
		for (const [i, text] of [
			[0, "Alpha claim "],
			[1, " and beta claim "],
			[2, " and gamma claim "],
		] as const) {
			await h.call("h.type", { text });
			await app.insertCitation([picks[i]!]);
		}
		await h.call("h.type", { text: " end." });
		await h.call("h.track", { on: true, author: "Reviewer" });
		// the reviewer deletes the middle citation (tracked) and types a sentence (tracked)
		const mid = (await app.readFields())[1]!;
		const p = mid.parsed!;
		await app.deleteCitation({ story: "main", idx: mid.idx }, p.kind === "item" ? p.data.citationID : "");
		await h.call("h.cursorEnd");
		await h.call("h.type", { text: " Reviewer sentence." });
		const before = await revisions();
		expect(before.some((r) => r.type === 2)).toBe(true); // the deletion
		expect(before.some((r) => r.type === 1 && r.text.includes("Reviewer sentence"))).toBe(true);
		await app.refreshAll();
		const after = await revisions();
		expect(after.length).toBe(before.length); // a refresh adds, accepts and rejects nothing
		expect(after.some((r) => /CSL_CITATION|citationID/.test(r.text))).toBe(false);
		expect((await h.call<{ on: boolean }>("h.track")).on).toBe(true);
		// accepting the reviewer's changes and refreshing renumbers the two that remain
		await h.call("h.acceptAll");
		await app.refreshAll();
		expect(await texts()).toEqual(["(1)", "(2)"]);
		await h.call("h.close");
	}, 120_000);

	test("note style with Track Changes on: the footnote citation is one tracked insertion and a refresh adds no JSON to the revisions", async () => {
		await h.call("h.newDoc");
		await app.setStyle("ibidnote", "en-US");
		await h.call("h.type", { text: "A claim" });
		await h.call("h.track", { on: true, author: "Reviewer" });
		await app.insertCitation([picks[0]!]);
		expect((await h.call<{ count: number }>("h.footnotes")).count).toBe(1);
		const revs = await revisions();
		expect(revs.some((r) => /CSL_CITATION|ZOTERO_ITEM|citationID/.test(r.text))).toBe(false);
		await app.refreshAll();
		expect((await app.readFields({ checkTracked: true })).every((f) => !f.tracked)).toBe(true);
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 120_000);

	test("ibid. and subsequent notes in real footnotes, then footnotes -> endnotes and back to the text", async () => {
		await h.call("h.newDoc");
		await app.setStyle("ibidnote", "en-US");
		for (const [i, text] of [
			[0, "First claim"],
			[0, " second claim"],
			[1, " third claim"],
			[0, " fourth claim"],
		] as const) {
			await h.call("h.type", { text });
			await app.insertCitation([picks[i]!]);
			await h.call("h.cursorEnd");
		}
		const t = (await app.readFields()).map((f) => f.text);
		expect(t[1]!.toLowerCase()).toContain("ibid");
		expect(t[3]!.toLowerCase()).not.toContain("ibid");
		await app.setNoteType(2);
		expect((await h.call<{ count: number }>("h.footnotes")).count).toBe(0);
		expect((await h.call<{ count: number }>("h.endnotes")).count).toBe(4);
		expect((await app.readFields())[1]!.text.toLowerCase()).toContain("ibid");
		await app.setStyle("vancouver", "en-US");
		expect((await h.call<{ count: number }>("h.endnotes")).count).toBe(0);
		expect(await texts()).toEqual(["(1)", "(1)", "(2)", "(1)"]);
		await h.call("h.close");
	}, 180_000);

	test("a field code in Zotero's own shape (MERGEFORMAT, schema, Zotero's numeric id) is read, refreshed and keeps its id", async () => {
		await h.call("h.newDoc");
		await h.call("h.type", { text: "Claim " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.type", { text: " end." });
		const f = (await app.readFields())[0]!;
		const p = parseFieldCode(f.code)!;
		if (p.kind !== "item") throw new Error("expected a citation");
		const zot = {
			...p.data,
			citationID: "zXy12345",
			properties: { formattedCitation: "(old)", plainCitation: "(old)", noteIndex: 0 },
			citationItems: p.data.citationItems.map((ci) => ({ ...ci, id: 77 })),
			schema: "https://github.com/citation-style-language/schema/raw/master/csl-citation.json",
		};
		await h.call("h.rawSetCode", { idx: f.idx, code: `ADDIN ZOTERO_ITEM CSL_CITATION ${JSON.stringify(zot)} \\* MERGEFORMAT` });
		const read = (await app.readFields())[0]!;
		expect(read.parsed?.kind).toBe("item");
		await app.refreshAll();
		const after = (await app.readFields())[0]!;
		const a = after.parsed!;
		expect(a.kind === "item" && a.data.citationID).toBe("zXy12345");
		expect(a.kind === "item" && a.data.citationItems[0]!.id).toBe(77);
		expect(after.text).toBe("(1)");
		await h.call("h.close");
	}, 120_000);

	test("author-year disambiguation shows 2020a / 2020b in the real field results and drops them when one citation is deleted", async () => {
		await h.call("h.newDoc");
		await app.setStyle("apa", "en-US");
		await h.call("h.type", { text: "One " });
		await app.insertCitation([picks[6]!]);
		await h.call("h.type", { text: " two " });
		await app.insertCitation([picks[7]!]);
		expect(await texts()).toEqual(["(Same, 2020a)", "(Same, 2020b)"]);
		const second = (await app.readFields())[1]!;
		const p = second.parsed!;
		await app.deleteCitation({ story: "main", idx: second.idx }, p.kind === "item" ? p.data.citationID : "");
		expect(await texts()).toEqual(["(Same, 2020)"]);
		await h.call("h.close");
	}, 120_000);

	test("citations inside a table follow document order, stay idempotent on refresh, and populate the bibliography", async () => {
		await h.call("h.newDoc");
		await app.setStyle("vancouver", "en-US");
		await h.call("h.type", { text: "Body claim " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.table", { rows: 2, cols: 2 });
		// insert the later cell before the earlier one so numbering must follow document order, not insertion order
		await h.call("h.cell", { table: 1, row: 2, col: 2 });
		await h.call("h.type", { text: "Cell 2,2 " });
		await app.insertCitation([picks[2]!, picks[3]!]);
		await h.call("h.cell", { table: 1, row: 1, col: 1 });
		await h.call("h.type", { text: "Cell 1,1 " });
		await app.insertCitation([picks[1]!]);
		await h.call("h.cursorEnd");
		await h.call("h.type", { text: "After table " });
		await app.insertCitation([picks[4]!]);
		await h.call("h.cursorEnd");
		await h.call("h.para");
		await app.insertBibliography();

		const fields = await app.readFields();
		expect(fields.map((f) => f.kind)).toEqual(["item", "item", "item", "item", "bibl"]);
		const items = fields.filter((f) => f.kind === "item");
		for (let i = 1; i < items.length; i++) expect(items[i]!.start).toBeGreaterThan(items[i - 1]!.end);
		const itemKeys = items.map((f) =>
			f.parsed?.kind === "item" ? f.parsed.data.citationItems.map((ci) => uriToKey(ci.uris[0] ?? "")) : [],
		);
		expect(itemKeys).toEqual([[key(1)], [key(2)], [key(3), key(4)], [key(5)]]);
		expect(items.map((f) => f.text)).toEqual(["(1)", "(2)", "(3,4)", "(5)"]);

		await app.refreshAll();
		expect(await texts()).toEqual(["(1)", "(2)", "(3,4)", "(5)"]);
		const second = await app.refreshAll();
		expect(second.updated).toBe(0);
		expect(await texts()).toEqual(["(1)", "(2)", "(3,4)", "(5)"]);

		const bib = (await app.readFields()).find((f) => f.kind === "bibl")!;
		expect(bib).toBeDefined();
		expect(bib.text.split("\r").filter((l) => l.trim().length > 0).length).toBe(5);
		await h.call("h.close");
	}, 120_000);

	/** Run an edit (`during`: what else happens to the document meanwhile) and answer how often the fields were read. */
	const readsOf = async (edit: () => Promise<unknown>, during?: () => Promise<unknown>) => {
		const real = h.call;
		let reads = 0;
		h.call = (async (method: string, params?: Record<string, unknown>) => {
			if (method === "doc.fields") reads++;
			if (method === "doc.begin" && during) {
				const once = during;
				during = undefined;
				await once();
			}
			return real.call(h, method, params);
		}) as typeof h.call;
		try {
			await edit();
		} finally {
			h.call = real;
		}
		return reads;
	};
	const readsOfInsert = (i: number, during?: () => Promise<unknown>) => readsOf(() => app.insertCitation([picks[i]!]), during);
	/** Split or delete the nth citation of the document, and answer how often the fields were read. */
	const readsOfEdit = async (edit: "splitCitation" | "deleteCitation", n: number, during?: () => Promise<unknown>) => {
		const f = (await app.readFields()).filter((x) => x.kind === "item")[n]!;
		const id = f.parsed!.kind === "item" ? f.parsed!.data.citationID : "";
		return readsOf(() => app[edit]({ story: f.story, idx: f.idx }, id), during);
	};
	const readsOfSplit = (n: number, during?: () => Promise<unknown>) => readsOfEdit("splitCitation", n, during);
	const readsOfDelete = (n: number, during?: () => Promise<unknown>) => readsOfEdit("deleteCitation", n, during);

	test("a delete reads the document once: text, table cell and note; again after typing, with Track Changes, or with a field inside the citation", async () => {
		await h.call("h.newDoc");
		await app.setStyle("vancouver", "en-US");
		await h.call("h.type", { text: "Alpha " });
		await h.call("h.plainField", { code: "PAGE" });
		await h.call("h.cursorEnd");
		for (const i of [0, 1, 2]) {
			await h.call("h.type", { text: " claim " });
			await app.insertCitation([picks[i]!]);
		}
		await h.call("h.type", { text: " omega." });
		await h.call("h.table", { rows: 1, cols: 2 });
		for (const [col, i] of [[1, 3], [2, 4]] as const) {
			await h.call("h.cell", { row: 1, col });
			await app.insertCitation([picks[i]!]);
		}
		await h.call("h.cursorEnd");
		await app.insertBibliography();
		await h.call("h.mainCursor", { start: 2 });
		await h.call("h.noteAdd", { story: "fn" });
		await h.call("h.noteSelect", { n: 1 });
		await app.insertCitation([picks[5]!]);
		await h.call("h.noteSelect", { n: 1 });
		await h.call("h.type", { text: " and " });
		await app.insertCitation([picks[6]!]);
		expect(await texts()).toEqual(["(1)", "(2)", "(3)", "(4)", "(5)", "(6)", "(7)"]);

		expect(await readsOfDelete(0)).toBe(1); // in the note, before another citation
		expect(await readsOfDelete(1)).toBe(1); // in the text, before the others and after a PAGE field
		expect(await readsOfDelete(3)).toBe(1); // in the first cell
		expect(await texts()).toEqual(["(1)", "(2)", "(3)", "(4)"]);
		expect((await app.refreshAll()).updated).toBe(0);

		expect(await readsOfDelete(1, () => h.call("h.type", { text: "typed" }))).toBe(2);
		expect(await texts()).toEqual(["(1)", "(2)", "(3)"]);
		// a field of the user's own inside the citation's text goes with it: two fields less
		const mid = (await app.readFields()).filter((f) => f.kind === "item")[1]!;
		await h.call("h.mainCursor", { start: mid.end - 2 });
		await h.call("h.plainField", { code: "PAGE" });
		expect(await readsOfDelete(1)).toBe(2);
		expect(await texts()).toEqual(["(1)", "(2)"]);
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.track", { on: true, author: "Reviewer" });
		expect(await readsOfDelete(1)).toBe(2);
		await h.call("h.track", { on: false });
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 240_000);

	test("renumbering writes the style's look over citations made bold or italic by hand, whole or in part, and leaves the text around them", async () => {
		await h.call("h.newDoc");
		await app.setStyle("vancouver", "en-US");
		for (const i of [0, 1, 2, 3]) {
			await h.call("h.type", { text: " claim " });
			await app.insertCitation([picks[i]!]);
		}
		await h.call("h.type", { text: " omega." });
		const cites = async () => (await app.readFields()).filter((f) => f.kind === "item");
		const [, bold, part] = await cites();
		// a field's result ends one position before the field does: "(2)" bold, and only the digit of "(3)" italic
		await h.call("h.setFont", { start: bold!.end - 4, end: bold!.end - 1, bold: 1, italic: 0 });
		await h.call("h.setFont", { start: part!.end - 3, end: part!.end - 2, bold: 0, italic: 1 });
		await h.call("h.setFont", { start: 1, end: 6, bold: 1, italic: 0 }); // the user's own word
		const look = async (f: { end: number }) => {
			const p = await h.call<{ italic: number; bold: number; sup: number; text: string }>("h.fontOf", { start: f.end - 4, end: f.end - 1 });
			return [p.text, p.bold, p.italic, p.sup];
		};
		expect((await look(bold!))[1]).not.toBe(0);
		expect((await look(part!))[2]).not.toBe(0);
		expect(await readsOfDelete(0)).toBe(1);
		const after = await cites();
		expect(await Promise.all(after.map(look))).toEqual([["(1)", 0, 0, 0], ["(2)", 0, 0, 0], ["(3)", 0, 0, 0]]);
		expect((await h.call<{ bold: number; text: string }>("h.fontOf", { start: 1, end: 6 }))).toMatchObject({ text: "claim", bold: -1 });
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 120_000);

	test("a new bibliography and a split read the document once: text, table cell, and a note with other citations", async () => {
		await h.call("h.newDoc");
		await app.setStyle("vancouver", "en-US");
		await h.call("h.type", { text: "Alpha " });
		await h.call("h.plainField", { code: "PAGE" });
		await h.call("h.cursorEnd");
		await app.insertCitation([picks[0]!, picks[1]!, picks[2]!]);
		await h.call("h.type", { text: " omega." });
		await h.call("h.table", { rows: 1, cols: 2 });
		await h.call("h.cell", { row: 1, col: 1 });
		await app.insertCitation([picks[3]!, picks[0]!]);
		await h.call("h.cell", { row: 1, col: 2 });
		await app.insertCitation([picks[4]!]);
		await h.call("h.cursorEnd");
		expect(await readsOf(() => app.insertBibliography())).toBe(1);
		const bibl = (await app.readFields()).at(-1)!;
		expect(bibl.kind).toBe("bibl");
		expect(bibl.text.split("\r").filter((l) => l.trim()).length).toBe(5);
		expect(await texts()).toEqual(["(1-3)", "(1,4)", "(5)"].map((t) => expect.stringMatching(t.replace(/[()]/g, "\\$&").replace("-", "[-–]"))));
		expect(await readsOfSplit(1)).toBe(1); // in the first cell
		expect(await readsOfSplit(0)).toBe(1);
		const split = await texts();
		expect(split.slice(0, 3)).toEqual(["(1)", "(2)", "(3)"]);
		expect([...split.slice(3, 5)].sort()).toEqual(["(1)", "(4)"]);
		expect(split[5]).toBe("(5)");
		expect((await app.refreshAll()).updated).toBe(0);
		// a tracked split, and one while the user types, are read again (inserted inside "Alpha", clear of the other citations)
		await h.call("h.mainCursor", { start: 2 });
		await app.insertCitation([picks[5]!, picks[1]!]);
		expect(await readsOfSplit(0, () => h.call("h.type", { text: "New words " }))).toBe(2);
		await h.call("h.mainCursor", { start: 1 });
		await app.insertCitation([picks[2]!, picks[3]!]);
		await h.call("h.track", { on: true, author: "Reviewer" });
		expect(await readsOfSplit(0)).toBe(2);
		await h.call("h.track", { on: false });
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 180_000);

	test("with citations in the text and in one note, a split and a new bibliography read the document once", async () => {
		await h.call("h.newDoc");
		await app.setStyle("vancouver", "en-US");
		await h.call("h.type", { text: "One two three " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.mainCursor", { start: 4 });
		await h.call("h.noteAdd", { story: "fn" });
		await h.call("h.noteSelect", { n: 1 });
		await app.insertCitation([picks[1]!, picks[2]!]);
		await h.call("h.noteSelect", { n: 1 });
		await h.call("h.type", { text: " and " });
		await app.insertCitation([picks[3]!]);
		const inNote = (await app.readFields()).findIndex((f) => f.parsed?.kind === "item" && f.parsed.data.citationItems.length === 2);
		expect(await readsOfSplit(inNote)).toBe(1);
		await h.call("h.mainCursor", { start: 0 });
		expect(await readsOf(() => app.insertBibliography())).toBe(1);
		const fields = await app.readFields();
		expect(fields.map((f) => f.story + ":" + f.kind)).toEqual(["main:bibl", "fn:item", "fn:item", "fn:item", "main:item"]);
		expect(fields.filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)", "(2)", "(3)", "(4)"]);
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 180_000);

	test("an insert among other citations and fields reads the document once, and again when it changed meanwhile", async () => {
		await h.call("h.newDoc");
		await app.setStyle("vancouver", "en-US");
		await h.call("h.type", { text: "Alpha " });
		await h.call("h.plainField", { code: "PAGE" });
		await h.call("h.cursorEnd");
		await h.call("h.type", { text: " beta " });
		expect(await readsOfInsert(0)).toBe(1);
		await h.call("h.type", { text: " omega." });
		await h.call("h.table", { rows: 1, cols: 2 });
		await h.call("h.cell", { row: 1, col: 2 });
		expect(await readsOfInsert(1)).toBe(1);
		await h.call("h.cursorEnd");
		await app.insertBibliography();
		// before every other field, then in the first cell: the later citations are renumbered in place
		await h.call("h.cursor", { start: 0 });
		expect(await readsOfInsert(2)).toBe(1);
		await h.call("h.cell", { row: 1, col: 1 });
		expect(await readsOfInsert(3)).toBe(1);
		expect(await texts()).toEqual(["(1)", "(2)", "(3)", "(4)"]);
		expect((await app.refreshAll()).updated).toBe(0);
		// typing, and a tracked change, while Zinc formats: read again
		await h.call("h.cursor", { start: 0 });
		expect(await readsOfInsert(4, () => h.call("h.type", { text: "New words " }))).toBe(2);
		await h.call("h.track", { on: true, author: "Reviewer" });
		await h.call("h.cursor", { start: 0 });
		expect(await readsOfInsert(5)).toBe(2);
		await h.call("h.track", { on: false });
		expect(await texts()).toEqual(["(1)", "(2)", "(3)", "(4)", "(5)", "(6)"]);
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 180_000);

	test("an insert into a new note reads the document once; one into a note that is there, or beside citations in the text, reads again", async () => {
		await h.call("h.newDoc");
		await app.setStyle("ibidnote", "en-US");
		await h.call("h.type", { text: "One two three " });
		expect(await readsOfInsert(0)).toBe(1);
		await h.call("h.mainCursor", { start: 4 });
		await h.call("h.noteAdd", { story: "fn" }); // a note of the user's own, before the citation's
		await h.call("h.noteSelect", { n: 1 });
		await h.call("h.type", { text: "My own note. " });
		await h.call("h.mainCursor", { start: 2 });
		expect(await readsOfInsert(0)).toBe(1);
		const notes = async () => (await app.readFields()).map((f) => [f.idx, f.note, f.text.toLowerCase().includes("ibid")]);
		expect(await notes()).toEqual([[1, 1, false], [2, 3, false]]);
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.noteSelect", { n: 2 });
		expect(await readsOfInsert(1)).toBe(2);
		expect((await app.readFields()).map((f) => f.note)).toEqual([1, 2, 3]);
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 180_000);

	test("table cell with Track Changes on: inserting a citation records an insertion only and a refresh adds no JSON to revisions", async () => {
		await h.call("h.newDoc");
		await app.setStyle("vancouver", "en-US");
		await h.call("h.type", { text: "Body claim " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.table", { rows: 2, cols: 2 });
		await h.call("h.cell", { table: 1, row: 1, col: 1 });
		await h.call("h.type", { text: "Cell 1,1 " });
		await h.call("h.cell", { table: 1, row: 2, col: 1 });
		await h.call("h.type", { text: "Cell 2,1 " });
		await app.insertCitation([picks[2]!]);

		await h.call("h.track", { on: true, author: "Reviewer" });
		await h.call("h.cell", { table: 1, row: 1, col: 1 });
		await app.insertCitation([picks[1]!]);
		expect(await texts()).toEqual(["(1)", "(2)", "(3)"]);

		await app.refreshAll();
		const revs = await revisions();
		expect(revs.length).toBeGreaterThan(0);
		expect(revs.every((r) => r.type === 1)).toBe(true); // tracked insertion only, no deletion or tracked formatting
		expect(revs.some((r) => /CSL_CITATION|ZOTERO_ITEM|ZOTERO_BIBL|citationID/.test(r.text))).toBe(false);
		expect((await app.readFields({ checkTracked: true })).every((f) => f.parsed !== null && !f.tracked)).toBe(true);
		expect((await app.refreshAll()).updated).toBe(0);
		expect((await h.call<{ on: boolean }>("h.track")).on).toBe(true);
		await h.call("h.close");
	}, 120_000);

	test("single-range reference list updates (first, middle, last with Bibliography style, numbered, two lists, empty) preserve undo and refresh=0", async () => {
		let lastAdd: { ok?: boolean; steps?: string } | null = null;
		const origCall = h.call.bind(h);
		h.call = (async <T = any>(m: string, p?: Record<string, unknown>): Promise<T> => {
			const r = await origCall<T>(m, p);
			if (m === "doc.addCitation") lastAdd = r as { ok?: boolean; steps?: string };
			return r;
		}) as typeof h.call;
		const waitPrepare = async () => {
			await h.call("doc.prepare", {});
			for (let i = 0; i < 40; i++) {
				await h.call("h.pump", { ms: 50 });
				if ((await h.call<{ running: boolean }>("doc.prepareStatus")).running === false) break;
			}
			await Bun.sleep(150);
		};
		try {
			// Empty list -> 1 entry -> 2 entries (APA), then middle + last (Bibliography style checked) + 1-undo + refresh=0
			await h.call("h.newDoc");
			await app.setStyle("apa", "en-US");
			await h.call("h.type", { text: "Solo " });
			await h.call("h.para");
			await app.insertBibliography(); // empty list
			await h.call("h.cursor", { start: 2 });
			await app.insertCitation([picks[2]!]); // Author3 (only entry)
			expect((await app.refreshAll()).updated).toBe(0);

			// Seed doc_copy via prepare, then insert Author1 (FIRST entry) and Author6 (LAST entry) and Author2 (MIDDLE)
			await waitPrepare();
			const beforeFirst = (await h.call<{ text: string }>("h.text")).text;
			await h.call("h.cursor", { start: 2 });
			await app.insertCitation([picks[0]!]); // Author1 -> FIRST
			expect((await app.refreshAll()).updated).toBe(0);
			await h.call("h.undo", { times: 1 });
			expect((await h.call<{ text: string }>("h.text")).text).toBe(beforeFirst);

			await h.call("h.cursor", { start: 2 });
			await app.insertCitation([picks[0]!]);
			await h.call("h.cursor", { start: 2 });
			await app.insertCitation([picks[5]!]); // Author6 -> LAST
			const bibStyle = await h.call<{ paragraphs: { style: string }[] }>("h.biblStyle");
			expect(bibStyle.paragraphs.length).toBe(3);
			expect(bibStyle.paragraphs.every((p) => p.style === "Bibliography")).toBe(true);
			expect((await app.refreshAll()).updated).toBe(0);

			await h.call("h.cursor", { start: 2 });
			await app.insertCitation([picks[1]!]); // Author2 -> MIDDLE
			expect((await app.refreshAll()).updated).toBe(0);
			await h.call("h.close");

			// Numbered style (Vancouver) renumber + chunked prepare cancel + unfinished prepare pick
			await h.call("h.newDoc");
			await app.setStyle("vancouver", "en-US");
			await h.call("h.type", { text: "One " });
			await app.insertCitation([picks[0]!]);
			await h.call("h.type", { text: " two " });
			await app.insertCitation([picks[1]!]);
			await h.call("h.para");
			await app.insertBibliography();
			await h.call("doc.prepare", {});
			await h.call("doc.cancelPrepare", {});
			const cancelled = await h.call<{ cancelled: boolean; done: boolean }>("doc.prepareStatus");
			expect(cancelled.cancelled).toBe(true);
			expect(cancelled.done).toBe(false);

			// Unfinished prepare + immediate pick must work
			await h.call("doc.prepare", {});
			await h.call("h.cursor", { start: 2 });
			await app.insertCitation([picks[2]!]);
			expect(await texts()).toEqual(["(1)", "(2)", "(3)"]);
			expect((await app.refreshAll()).updated).toBe(0);
			expect(lastAdd).not.toBeNull();

			// Updating > 10 fields (PauseLayout threshold) must never change Word's Pagination, spelling, or grammar options.
			for (let i = 0; i < 9; i++) {
				await h.call("h.cursor", { start: 2 });
				await h.call("h.type", { text: " x " });
				await app.insertCitation([picks[i % picks.length]!]);
			}
			const optsBefore = await origCall<{ pagination: boolean; spell: boolean; grammar: boolean }>("h.wordOptions");
			await h.call("h.cursor", { start: 2 });
			await app.insertCitation([picks[3]!]); // renumbers 12 citations + bibliography (> ManyWrites)
			expect(await origCall("h.wordOptions")).toEqual(optsBefore);
			let optsDuring: { pagination: boolean; spell: boolean; grammar: boolean } | undefined;
			h.call = (async <T = any>(m: string, p?: Record<string, unknown>): Promise<T> => {
				if (m === "doc.setMany" && !optsDuring) optsDuring = await origCall("h.wordOptions");
				return origCall<T>(m, p);
			}) as typeof h.call;
			await app.setStyle("apa", "en-US"); // runs doc.begin (PauseLayout active) -> doc.setMany (> 10 writes) -> doc.end
			expect(optsDuring).toEqual(optsBefore);
			expect(await origCall("h.wordOptions")).toEqual(optsBefore);
			await h.call("h.close");
		} finally {
			h.call = origCall;
		}
	}, 180_000);

	test("note style (chicago-notes-bibliography) creates footnotes/endnotes, updates subsequent notes, and restores in one undo", async () => {
		// Footnotes (noteType = 1)
		await h.call("h.newDoc");
		await app.setStyle("chicago-notes-bibliography", "en-US");
		await h.call("h.type", { text: "Claim one" });
		await app.insertCitation([picks[0]!]);
		await h.call("h.cursorEnd");
		await h.call("h.type", { text: " claim two" });
		const beforeFn = (await app.readFields()).filter((f) => f.story === "fn").map((f) => f.text);
		expect(beforeFn.length).toBe(1);
		const repFn = await app.insertCitation([picks[0]!]);
		expect(repFn.citations).toBe(2);
		const afterFn = (await app.readFields()).filter((f) => f.story === "fn").map((f) => f.text);
		expect(afterFn.length).toBe(2);
		// Second citation to the same item uses a shorter subsequent form
		expect(afterFn[1]!.length).toBeLessThan(afterFn[0]!.length);
		expect((await app.refreshAll()).updated).toBe(0);
		expect((await h.call<{ ok: boolean }>("h.undo", { times: 1 })).ok).toBe(true);
		expect((await app.readFields()).filter((f) => f.story === "fn").length).toBe(1);
		await h.call("h.close");

		// Endnotes (noteType = 2)
		await h.call("h.newDoc");
		await app.setStyle("chicago-notes-bibliography", "en-US");
		await app.setNoteType(2);
		await h.call("h.type", { text: "Endnote one" });
		await app.insertCitation([picks[0]!]);
		await h.call("h.cursorEnd");
		await h.call("h.type", { text: " endnote two" });
		const repEn = await app.insertCitation([picks[1]!]);
		expect(repEn.citations).toBe(2);
		expect((await app.readFields()).filter((f) => f.story === "en").length).toBe(2);
		expect((await app.refreshAll()).updated).toBe(0);
		expect((await h.call<{ ok: boolean }>("h.undo", { times: 1 })).ok).toBe(true);
		expect((await app.readFields()).filter((f) => f.story === "en").length).toBe(1);
		await h.call("h.close");
	}, 120_000);
});
