// Comprehensive test and parity suite for the optional Hayagriva citation backend.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdirSync, readFileSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Database } from "bun:sqlite";
import type { ZoteroItemData } from "../../src/api-types";
import { citeService, handleCiteApi } from "../../src/cite/api";
import type { CslItem, Run } from "../../src/cite/docfields";
import {
	type BibliographyEdits,
	CslFormatter,
	type DocCitation,
	type FormatResult,
	type StyleSource,
	libraryItemToCsl,
} from "../../src/cite/docformat";
import { StyleStore, clearEngineCache, formatItems, isHayagrivaAvailable, previewItems } from "../../src/cite/engine";
import type { CiteEngine, CiteFormat } from "../../src/cite/types";
import { openDb } from "../../src/db";
import { insertItem, tempDir } from "../fixture";

const FIX = join(import.meta.dir, "fixtures");
const readFixture = (f: string) => readFileSync(join(FIX, f), "utf8");

// Note style: full form first, "ibid" / "supra" afterwards, year suffix disambiguation
const MINI_NOTE = `<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0" default-locale="en-US">
  <info><title>Mini Note</title><id>http://www.zotero.org/styles/mini-note</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation disambiguate-add-year-suffix="true" disambiguate-add-names="true">
    <layout delimiter="; " suffix=".">
      <choose>
        <if position="ibid-with-locator"><text term="ibid"/></if>
        <else-if position="ibid"><text term="ibid"/></else-if>
        <else-if position="subsequent"><names variable="author"><name form="short"/></names><text value=", supra"/></else-if>
        <else>
          <names variable="author"><name/></names>
          <text variable="title" font-style="italic" prefix=", "/>
          <date variable="issued" prefix=" (" suffix=")"><date-part name="year"/></date>
        </else>
      </choose>
    </layout>
  </citation>
  <bibliography><sort><key variable="author"/></sort><layout><names variable="author"><name/></names><text variable="title" prefix=". " font-style="italic"/></layout></bibliography>
</style>`;

// Style with no <bibliography> element: citation mode works, bibliography mode returns 422
const NO_BIB = `<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Citation Only</title><id>http://www.zotero.org/styles/no-bib</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation>
    <layout prefix="(" suffix=")" delimiter="; ">
      <names variable="author"><name form="short"/></names>
      <date variable="issued" prefix=", "><date-part name="year"/></date>
    </layout>
  </citation>
</style>`;

const makeCustomStyle = (prefix: string) => `<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Editable Style</title><id>http://www.zotero.org/styles/editable</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  <citation>
    <layout prefix="[" suffix="]">
      <names variable="author"><name form="short"/></names>
    </layout>
  </citation>
  <bibliography>
    <layout>
      <text value="${prefix}: "/>
      <names variable="author"><name form="short"/></names>
      <text variable="title" prefix=" — "/>
    </layout>
  </bibliography>
</style>`;

const mockFetch = async (url: string): Promise<Response> => {
	if (url.endsWith("/styles/vancouver")) return new Response(readFixture("vancouver.csl"));
	if (url.endsWith("/styles/apa")) return new Response(readFixture("apa.csl"));
	if (url.endsWith("/styles/mini-note")) return new Response(MINI_NOTE);
	if (url.endsWith("/styles/no-bib")) return new Response(NO_BIB);
	if (url.endsWith("locales-en-US.xml")) return new Response(readFixture("locales-en-US.xml"));
	return new Response("nope", { status: 404 });
};

const styleSource: StyleSource = {
	styleXml: async (id) => {
		if (id === "mini-note") return MINI_NOTE;
		if (id === "no-bib") return NO_BIB;
		return readFixture(`${id}.csl`);
	},
	localeXml: async (l) => (l === "en-US" ? readFixture("locales-en-US.xml") : null),
};

const JOURNAL_ITEM: ZoteroItemData = {
	key: "JOURNAL1",
	itemType: "journalArticle",
	title: "Enhanced recovery after surgery in liver transplantation",
	creators: [
		{ creatorType: "author", firstName: "Jane", lastName: "Smith" },
		{ creatorType: "author", firstName: "Alan B", lastName: "Jones" },
	],
	publicationTitle: "New England Journal of Medicine",
	journalAbbreviation: "N Engl J Med",
	volume: "382",
	issue: "5",
	pages: "123-130",
	date: "2020-03-15",
	DOI: "10.1000/xyz123",
};

const BOOK_ITEM: ZoteroItemData = {
	key: "BOOK0001",
	itemType: "book",
	title: "Principles of Surgery",
	creators: [{ creatorType: "author", firstName: "Seymour", lastName: "Schwartz" }],
	publisher: "McGraw-Hill",
	place: "New York",
	date: "2019",
	edition: "11",
};

const CHAPTER_ITEM: ZoteroItemData = {
	key: "CHAPT001",
	itemType: "bookSection",
	title: "Cellular pathways in oncology",
	creators: [
		{ creatorType: "author", firstName: "Priya", lastName: "Patel" },
		{ creatorType: "editor", firstName: "David", lastName: "Miller" },
	],
	bookTitle: "Modern Molecular Biology",
	publisher: "Oxford University Press",
	place: "Oxford",
	pages: "45-78",
	date: "2021",
};

const CONF_ITEM: ZoteroItemData = {
	key: "CONF0001",
	itemType: "conferencePaper",
	title: "Scaling citation engines",
	creators: [
		{ creatorType: "author", firstName: "Wei", lastName: "Chen" },
		{ creatorType: "author", firstName: "Lucas", lastName: "Meyer" },
	],
	proceedingsTitle: "Proceedings of the International Symposium on Document Systems",
	conferenceName: "ISDS",
	place: "Berlin",
	pages: "101-112",
	date: "2022",
	DOI: "10.1000/conf2022",
};

const WEBPAGE_ITEM: ZoteroItemData = {
	key: "WEBP0001",
	itemType: "webpage",
	title: "Global health guidelines",
	creators: [{ creatorType: "author", name: "World Health Organization" }],
	websiteTitle: "WHO Digital Library",
	url: "https://example.org/who/guidelines",
	date: "2023-06-01",
	accessDate: "2024-02-10T00:00:00Z",
};

const MARKUP_ITEM: ZoteroItemData = {
	key: "MARK0001",
	itemType: "journalArticle",
	title: "Alpha & omega: <i>in vitro</i> analysis of <i>E. coli</i>",
	creators: [{ creatorType: "author", firstName: "Maria", lastName: "Garcia" }],
	publicationTitle: "Journal of Microbiology & Genetics",
	journalAbbreviation: "J Microbiol Genet",
	volume: "19",
	issue: "2",
	pages: "88-96",
	date: "2024-01-20",
	DOI: "10.1000/micro2024",
};

const RICH_DATASET: ZoteroItemData[] = [JOURNAL_ITEM, BOOK_ITEM, CHAPTER_ITEM, CONF_ITEM, WEBPAGE_ITEM, MARKUP_ITEM];

function compareDocResults(a: FormatResult, b: FormatResult): string[] {
	const diffs: string[] = [];
	for (const [cid, out] of b.citations) {
		const got = a.citations.get(cid);
		if (got?.plain !== out.plain || got?.rtf !== out.rtf) diffs.push(`${cid}: "${got?.plain}" != "${out.plain}"`);
	}
	for (const cid of a.citations.keys()) if (!b.citations.has(cid)) diffs.push(`${cid}: extra`);
	const ea = a.bibliography?.all.map((e) => [e.ids.join(","), JSON.stringify(e.runs), e.omitted, e.custom]) ?? [];
	const eb = b.bibliography?.all.map((e) => [e.ids.join(","), JSON.stringify(e.runs), e.omitted, e.custom]) ?? [];
	if (JSON.stringify(ea) !== JSON.stringify(eb)) diffs.push("bibliography differs");
	return diffs;
}

describe("hayagriva native availability", () => {
	test("native Hayagriva backend is available", () => {
		expect(isHayagrivaAvailable()).toBe(true);
	});
});

describe("hayagriva APA bibliography & citation", () => {
	test("APA bibliography in html, text, and rtf", async () => {
		expect(isHayagrivaAvailable()).toBe(true);
		const store = new StyleStore(tempDir(), mockFetch);
		const r = await formatItems(store, {
			items: [JOURNAL_ITEM, BOOK_ITEM],
			style: "apa",
			locale: "en-US",
			mode: "bibliography",
			formats: ["html", "text", "rtf"],
			engine: "hayagriva",
		});

		expect(r.html).toBeDefined();
		expect(r.html).toContain('<div class="csl-bib-body">');
		expect(r.html).toContain('<div class="csl-entry">');
		expect(r.html).toContain("<i>");
		expect(r.html).toContain("New England Journal of Medicine");
		expect(r.html).toContain("Principles of Surgery");

		expect(r.text).toBeDefined();
		expect(r.text).toContain("Smith");
		expect(r.text).toContain("Jones");
		expect(r.text).toContain("2020");
		expect(r.text).toContain("Enhanced recovery after surgery in liver transplantation");
		expect(r.text).toContain("New England Journal of Medicine");
		expect(r.text).toContain("382");
		expect(r.text).toContain("123");
		expect(r.text).toContain("130");
		expect(r.text).toContain("10.1000/xyz123");
		expect(r.text).toContain("Schwartz");
		expect(r.text).toContain("2019");
		expect(r.text).toContain("Principles of Surgery");
		expect(r.text).toContain("McGraw-Hill");

		expect(r.rtf).toBeDefined();
		expect(r.rtf!.startsWith("{\\rtf1\\ansi")).toBe(true);
		expect(r.rtf!.endsWith("}")).toBe(true);
		expect(r.rtf).toContain("Smith");
		expect(r.rtf).toContain("Schwartz");
	});

	test("APA in-text citation in html, text, and rtf", async () => {
		expect(isHayagrivaAvailable()).toBe(true);
		const store = new StyleStore(tempDir(), mockFetch);
		const r = await formatItems(store, {
			items: [JOURNAL_ITEM, BOOK_ITEM],
			style: "apa",
			locale: "en-US",
			mode: "citation",
			formats: ["html", "text", "rtf"],
			engine: "hayagriva",
		});

		for (const f of ["html", "text", "rtf"] as const) {
			expect(r[f]).toBeDefined();
			expect(r[f]!.length).toBeGreaterThan(0);
			expect(r[f]).toContain("Schwartz");
			expect(r[f]).toContain("2019");
			expect(r[f]).toContain("Smith");
			expect(r[f]).toContain("Jones");
			expect(r[f]).toContain("2020");
		}
	});
});

describe("hayagriva Vancouver numeric bibliography & citation", () => {
	test("Vancouver numbered bibliography and citation (html, text, rtf)", async () => {
		expect(isHayagrivaAvailable()).toBe(true);
		const store = new StyleStore(tempDir(), mockFetch);

		const bib = await formatItems(store, {
			items: [JOURNAL_ITEM, BOOK_ITEM],
			style: "vancouver",
			locale: "en-US",
			mode: "bibliography",
			formats: ["html", "text", "rtf"],
			engine: "hayagriva",
		});

		expect(bib.html).toContain('<div class="csl-bib-body">');
		expect(bib.html).toContain('<div class="csl-entry">');
		expect(bib.text).toContain("1.");
		expect(bib.text).toContain("2.");
		expect(bib.text).toContain("Smith");
		expect(bib.text).toContain("Jones");
		expect(bib.text).toContain("Schwartz");
		expect(bib.text).toContain("10.1000/xyz123");
		expect(bib.rtf!.startsWith("{\\rtf1\\ansi")).toBe(true);
		expect(bib.rtf!.endsWith("}")).toBe(true);

		const cit = await formatItems(store, {
			items: [JOURNAL_ITEM, BOOK_ITEM],
			style: "vancouver",
			locale: "en-US",
			mode: "citation",
			formats: ["html", "text", "rtf"],
			engine: "hayagriva",
		});

		for (const f of ["html", "text", "rtf"] as const) {
			expect(cit[f]).toBeDefined();
			expect(cit[f]).toContain("1");
			expect(cit[f]).toContain("2");
		}
	});
});

describe("hayagriva note style (mini-note)", () => {
	test("previewItems sets note: true and renders sequential ibid/subsequent citations and bibliography", async () => {
		expect(isHayagrivaAvailable()).toBe(true);
		const store = new StyleStore(tempDir(), mockFetch);
		const a: ZoteroItemData = {
			key: "NOTE0001",
			itemType: "journalArticle",
			title: "First study on note citations",
			creators: [{ creatorType: "author", firstName: "Anna", lastName: "Smith" }],
			date: "2020",
		};
		const b: ZoteroItemData = {
			key: "NOTE0002",
			itemType: "book",
			title: "Second monograph",
			creators: [{ creatorType: "author", firstName: "Ben", lastName: "Jones" }],
			date: "2019",
		};

		const pv = await previewItems(store, {
			items: [a, a, b, a],
			style: "mini-note",
			locale: "en-US",
			engine: "hayagriva",
		});

		expect(pv.note).toBe(true);
		expect(pv.citations.length).toBe(4);
		expect(pv.citations[0]).toContain("Smith");
		expect(pv.citations[0]).toContain("First study on note citations");
		expect(pv.citations[0]).toContain("2020");
		expect(pv.citations[1]).toMatch(/ibid/i);
		expect(pv.citations[2]).toContain("Jones");
		expect(pv.citations[2]).toContain("Second monograph");
		expect(pv.citations[3]).toContain("Smith");
		expect(pv.citations[3]).toContain("supra");
		expect(pv.bibliography).toContain("csl-entry");
		expect(pv.bibliography).toContain("Smith");
		expect(pv.bibliography).toContain("Jones");
	});
});

describe("hayagriva disambiguation & state isolation across calls", () => {
	test("same-author same-year gets 2020a/2020b; next single-item call has no stale suffix; edited item reflects new data", async () => {
		expect(isHayagrivaAvailable()).toBe(true);
		const store = new StyleStore(tempDir(), mockFetch);
		const work1: ZoteroItemData = {
			key: "SAMEKEY1",
			itemType: "journalArticle",
			title: "Alpha cohort study",
			creators: [{ creatorType: "author", firstName: "Anna", lastName: "Smith" }],
			publicationTitle: "Journal of Clinical Trials",
			volume: "10",
			pages: "1-10",
			date: "2020",
		};
		const work2: ZoteroItemData = {
			key: "SAMEKEY2",
			itemType: "journalArticle",
			title: "Beta cohort study",
			creators: [{ creatorType: "author", firstName: "Anna", lastName: "Smith" }],
			publicationTitle: "Journal of Clinical Trials",
			volume: "11",
			pages: "11-20",
			date: "2020",
		};

		// 1. Disambiguation across two same-author same-year works
		const bothBib = await formatItems(store, {
			items: [work1, work2],
			style: "apa",
			locale: "en-US",
			mode: "bibliography",
			formats: ["text"],
			engine: "hayagriva",
		});
		expect(bothBib.text).toContain("2020a");
		expect(bothBib.text).toContain("2020b");

		const bothCit = await formatItems(store, {
			items: [work1, work2],
			style: "apa",
			locale: "en-US",
			mode: "citation",
			formats: ["text"],
			engine: "hayagriva",
		});
		expect(bothCit.text).toContain("2020a");
		expect(bothCit.text).toContain("2020b");

		// 2. Next call with a single item must NOT retain stale 2020a/2020b disambiguation suffix
		const single = await formatItems(store, {
			items: [work1],
			style: "apa",
			locale: "en-US",
			mode: "bibliography",
			formats: ["text"],
			engine: "hayagriva",
		});
		expect(single.text).toContain("2020");
		expect(single.text).not.toContain("2020a");
		expect(single.text).not.toContain("2020b");

		// 3. Same key with edited title & year must reflect updated fields (no stale item cache)
		const edited: ZoteroItemData = {
			...work1,
			title: "Updated gamma cohort analysis",
			date: "2023",
		};
		const afterEdit = await formatItems(store, {
			items: [edited],
			style: "apa",
			locale: "en-US",
			mode: "bibliography",
			formats: ["text"],
			engine: "hayagriva",
		});
		expect(afterEdit.text).toContain("Updated gamma cohort analysis");
		expect(afterEdit.text).toContain("2023");
		expect(afterEdit.text).not.toContain("Alpha cohort study");
		expect(afterEdit.text).not.toContain("2020");

		// clearEngineCache should be safe to invoke and leave subsequent calls working
		clearEngineCache();
		const afterClear = await formatItems(store, {
			items: [edited],
			style: "apa",
			locale: "en-US",
			mode: "citation",
			formats: ["text"],
			engine: "hayagriva",
		});
		expect(afterClear.text).toContain("Smith");
		expect(afterClear.text).toContain("2023");
	});
});

describe("hayagriva HTTP API & settings toggle", () => {
	let db: Database;
	let dir: string;

	beforeAll(() => {
		dir = tempDir();
		db = openDb(join(dir, "library.sqlite"));
		insertItem(db, { ...JOURNAL_ITEM });
		insertItem(db, { ...BOOK_ITEM });
	});

	afterAll(() => db.close(true));

	const call = async (method: string, path: string, body?: unknown) => {
		citeService(db, { dir, fetch: mockFetch });
		const res = await handleCiteApi(
			new Request("http://x" + path, {
				method,
				headers: { "Content-Type": "application/json" },
				body: body === undefined ? undefined : JSON.stringify(body),
			}),
			db,
		);
		return { status: res!.status, json: (await res!.json()) as any };
	};

	test("settings report backend availability and only persist hayagriva when it can run", async () => {
		const s = await call("GET", "/api/cite/settings");
		expect(s.json.hayagrivaAvailable).toBe(isHayagrivaAvailable());
		const put = await call("PUT", "/api/cite/settings", { engine: "hayagriva" });
		expect(put.json.engine).toBe(isHayagrivaAvailable() ? "hayagriva" : "citeproc");
		await call("PUT", "/api/cite/settings", { engine: "citeproc" });
	});

	test("settings toggle, validation, format/preview routing, per-request override, and 422 on no-bibliography style", async () => {
		expect(isHayagrivaAvailable()).toBe(true);

		// Default setting is citeproc
		const s0 = await call("GET", "/api/cite/settings");
		expect(s0.status).toBe(200);
		expect(s0.json.engine).toBe("citeproc");

		// Switch default engine to hayagriva
		const s1 = await call("PUT", "/api/cite/settings", { engine: "hayagriva" });
		expect(s1.status).toBe(200);
		expect(s1.json.engine).toBe("hayagriva");
		expect((await call("GET", "/api/cite/settings")).json.engine).toBe("hayagriva");

		// Invalid engine returns 400 and does not clobber stored setting
		const bad = await call("PUT", "/api/cite/settings", { engine: "invalid" });
		expect(bad.status).toBe(400);
		expect((await call("GET", "/api/cite/settings")).json.engine).toBe("hayagriva");

		// POST /api/cite/format uses hayagriva from settings
		const fmt = await call("POST", "/api/cite/format", {
			keys: ["JOURNAL1", "BOOK0001"],
			style: "apa",
			format: ["html", "text", "rtf"],
		});
		expect(fmt.status).toBe(200);
		expect(fmt.json.keys).toEqual(["JOURNAL1", "BOOK0001"]);
		expect(fmt.json.html).toContain('<div class="csl-bib-body">');
		expect(fmt.json.text).toContain("Smith");
		expect(fmt.json.text).toContain("Schwartz");
		expect(fmt.json.rtf.startsWith("{\\rtf1\\ansi")).toBe(true);

		// GET /api/cite/styles/preview uses hayagriva from settings
		const pv = await call("GET", "/api/cite/styles/preview?id=apa&items=JOURNAL1,BOOK0001");
		expect(pv.status).toBe(200);
		expect(pv.json.note).toBe(false);
		expect(pv.json.citations.length).toBe(2);
		expect(pv.json.citations[0]).toContain("Smith");
		expect(pv.json.citations[1]).toContain("Schwartz");
		expect(pv.json.bibliography).toContain("csl-entry");

		// Per-request engine override: setting is hayagriva, request forces citeproc
		const overrideToCiteproc = await call("POST", "/api/cite/format", {
			keys: ["JOURNAL1"],
			style: "apa",
			format: "text",
			engine: "citeproc",
		});
		expect(overrideToCiteproc.status).toBe(200);
		expect(overrideToCiteproc.json.text).toContain("Smith, J., & Jones, A. B.");

		// Per-request engine override: setting is citeproc, request forces hayagriva
		await call("PUT", "/api/cite/settings", { engine: "citeproc" });
		const overrideToHayagriva = await call("POST", "/api/cite/format", {
			keys: ["JOURNAL1", "BOOK0001"],
			style: "vancouver",
			mode: "citation",
			format: "text",
			engine: "hayagriva",
		});
		expect(overrideToHayagriva.status).toBe(200);
		expect(overrideToHayagriva.json.text).toContain("1");
		expect(overrideToHayagriva.json.text).toContain("2");

		// Style with no <bibliography> returns 422 in bibliography mode, 200 in citation mode
		const noBibErr = await call("POST", "/api/cite/format", {
			keys: ["JOURNAL1"],
			style: "no-bib",
			mode: "bibliography",
			format: "html",
			engine: "hayagriva",
		});
		expect(noBibErr.status).toBe(422);

		const noBibCit = await call("POST", "/api/cite/format", {
			keys: ["JOURNAL1"],
			style: "no-bib",
			mode: "citation",
			format: "text",
			engine: "hayagriva",
		});
		expect(noBibCit.status).toBe(200);
		expect(noBibCit.json.text).toContain("Smith");
		expect(noBibCit.json.text).toContain("2020");
	});
});

describe("hayagriva whole-document CslFormatter parity", () => {
	const itemsMap = new Map<string, CslItem>([
		["JOURNAL1", libraryItemToCsl(JOURNAL_ITEM)],
		["BOOK0001", libraryItemToCsl(BOOK_ITEM)],
		["CHAPT001", libraryItemToCsl(CHAPTER_ITEM)],
	]);

	for (const style of ["apa", "vancouver"] as const) {
		test(`${style}: format() and formatDocument() produce identical results across edits`, async () => {
			expect(isHayagrivaAvailable()).toBe(true);
			const fFresh = await CslFormatter.create(styleSource, style, "en-US", "hayagriva");
			const fDoc = await CslFormatter.create(styleSource, style, "en-US", "hayagriva");

			const doc1: DocCitation[] = [
				{ citationID: "c1", noteIndex: 0, items: [{ id: "JOURNAL1" }] },
				{ citationID: "c2", noteIndex: 0, items: [{ id: "BOOK0001" }] },
			];
			expect(compareDocResults(fDoc.formatDocument(doc1, itemsMap), fFresh.format(doc1, itemsMap))).toEqual([]);

			// Insert a new citation and add an uncited item
			const doc2: DocCitation[] = [
				doc1[0]!,
				{ citationID: "c3", noteIndex: 0, items: [{ id: "BOOK0001" }, { id: "JOURNAL1" }] },
				doc1[1]!,
			];
			expect(
				compareDocResults(
					fDoc.formatDocument(doc2, itemsMap, ["CHAPT001"]),
					fFresh.format(doc2, itemsMap, ["CHAPT001"]),
				),
			).toEqual([]);

			// Delete a citation
			const doc3: DocCitation[] = [doc2[0]!, doc2[2]!];
			expect(compareDocResults(fDoc.formatDocument(doc3, itemsMap), fFresh.format(doc3, itemsMap))).toEqual([]);

			// Clear all citations -> empty bibliography
			const emptyDoc = fDoc.formatDocument([], itemsMap);
			const emptyFresh = fFresh.format([], itemsMap);
			expect(emptyDoc.citations.size).toBe(0);
			expect(emptyDoc.bibliography?.entries ?? []).toEqual(emptyFresh.bibliography?.entries ?? []);
			expect(emptyDoc.bibliography?.entries ?? []).toEqual([]);
		});
	}

	test("APA: locator, prefix, suffix, suppress-author, uncited, unresolved item, BibliographyEdits, and styleFormat", async () => {
		expect(isHayagrivaAvailable()).toBe(true);
		const fmt = await CslFormatter.create(styleSource, "apa", "en-US", "hayagriva");

		const citations: DocCitation[] = [
			{
				citationID: "c-affix",
				noteIndex: 0,
				items: [{ id: "JOURNAL1", locator: "42", label: "page", prefix: "see ", suffix: ", for details" }],
			},
			{
				citationID: "c-suppress",
				noteIndex: 0,
				items: [{ id: "JOURNAL1", "suppress-author": true }],
			},
			{
				citationID: "c-missing-only",
				noteIndex: 0,
				items: [{ id: "NO_SUCH_ITEM" }],
			},
			{
				citationID: "c-mixed",
				noteIndex: 0,
				items: [{ id: "BOOK0001" }, { id: "NO_SUCH_ITEM" }],
			},
		];

		const res = fmt.format(citations, itemsMap, ["CHAPT001"], true);

		// Locator, prefix, suffix
		const affix = res.citations.get("c-affix");
		expect(affix).toBeDefined();
		expect(affix!.plain).toContain("see");
		expect(affix!.plain).toContain("42");
		expect(affix!.plain).toMatch(/p\.\s*42/);
		expect(affix!.plain).toContain("for details");

		// Suppress-author omits Smith/Jones but keeps year
		const suppressed = res.citations.get("c-suppress");
		expect(suppressed).toBeDefined();
		expect(suppressed!.plain).toContain("2020");
		expect(suppressed!.plain).not.toContain("Smith");
		expect(suppressed!.plain).not.toContain("Jones");

		// Missing-only citation is skipped cleanly; mixed keeps the valid item
		expect(res.citations.has("c-missing-only")).toBe(false);
		expect(res.citations.get("c-mixed")?.plain).toContain("Schwartz");
		expect(res.citations.get("c-mixed")?.plain).toContain("2019");

		// Uncited CHAPT001 appears in bibliography alongside cited JOURNAL1 and BOOK0001
		expect(res.bibliography).not.toBeNull();
		const bib = res.bibliography!;
		expect(bib.entries.length).toBe(3);
		expect(bib.entries.some((e) => e.includes("Patel") && e.includes("Cellular pathways"))).toBe(true);

		// styleFormat populated for APA (hanging-indent="true" -> indent: 720, firstLineIndent: -720)
		expect(bib.hanging).toBe(true);
		expect(bib.styleFormat.indent).toBe(720);
		expect(bib.styleFormat.firstLineIndent).toBe(-720);
		expect(bib.styleFormat.lineSpacing).toBeGreaterThan(0);

		// wantBibliography = false returns null bibliography
		const noBib = fmt.format(citations, itemsMap, ["CHAPT001"], false);
		expect(noBib.bibliography).toBeNull();

		// BibliographyEdits: omitted & custom entry replacement
		const customRuns: Run[] = [{ t: "My " }, { t: "custom", i: 1 }, { t: " entry" }];
		const edits: BibliographyEdits = {
			omitted: new Set(["BOOK0001"]),
			custom: new Map([["JOURNAL1", customRuns]]),
		};
		const edited = fmt.format(citations, itemsMap, ["CHAPT001"], true, edits);
		const ebib = edited.bibliography!;
		expect(ebib.all.length).toBe(3);
		const bookEntry = ebib.all.find((e) => e.ids.includes("BOOK0001"))!;
		expect(bookEntry.omitted).toBe(true);
		const journalEntry = ebib.all.find((e) => e.ids.includes("JOURNAL1"))!;
		expect(journalEntry.custom).toBe(true);
		expect(journalEntry.runs).toEqual(customRuns);
		expect(journalEntry.defaultRuns).not.toEqual(customRuns);
		// Omitted entry is excluded from rendered entries, custom text replaces journal entry
		expect(ebib.entries.length).toBe(2);
		expect(ebib.entries.some((e) => e.includes("Schwartz"))).toBe(false);
		expect(ebib.entries).toContain("My custom entry");
		expect(ebib.entries.some((e) => e.includes("Patel"))).toBe(true);
	});

	test("Vancouver: unresolved citation skipped without shifting numbering; styleFormat populated", async () => {
		expect(isHayagrivaAvailable()).toBe(true);
		const fmt = await CslFormatter.create(styleSource, "vancouver", "en-US", "hayagriva");
		const withMissing: DocCitation[] = [
			{ citationID: "c1", noteIndex: 0, items: [{ id: "BOOK0001" }] },
			{ citationID: "c-bad", noteIndex: 0, items: [{ id: "MISSING1" }] },
			{ citationID: "c2", noteIndex: 0, items: [{ id: "JOURNAL1" }] },
		];
		const withoutMissing: DocCitation[] = [withMissing[0]!, withMissing[2]!];
		const got = fmt.format(withMissing, itemsMap);
		const want = fmt.format(withoutMissing, itemsMap);

		expect(got.citations.has("c-bad")).toBe(false);
		expect(compareDocResults(got, want)).toEqual([]);
		expect(got.citations.get("c1")?.plain).toContain("1");
		expect(got.citations.get("c2")?.plain).toContain("2");
		expect(got.bibliography).not.toBeNull();
		expect(got.bibliography!.secondFieldAlign).toBe(true);
	});
});

describe("hayagriva style cache invalidation on disk edit", () => {
	test("editing a .csl file on disk immediately changes Hayagriva output on the next call", async () => {
		expect(isHayagrivaAvailable()).toBe(true);
		const dir = tempDir();
		mkdirSync(join(dir, "styles"), { recursive: true });
		const styleFile = join(dir, "styles", "editable.csl");
		writeFileSync(styleFile, makeCustomStyle("PREFIX-ONE"), "utf8");

		const store = new StyleStore(dir, mockFetch);
		const first = await formatItems(store, {
			items: [JOURNAL_ITEM],
			style: "editable",
			locale: "en-US",
			mode: "bibliography",
			formats: ["text"],
			engine: "hayagriva",
		});
		expect(first.text).toContain("PREFIX-ONE");
		expect(first.text).not.toContain("PREFIX-TWO-UPDATED");

		// Overwrite the style file on disk (different content + size + bumped mtime)
		writeFileSync(styleFile, makeCustomStyle("PREFIX-TWO-UPDATED"), "utf8");
		const future = new Date(Date.now() + 5_000);
		utimesSync(styleFile, future, future);

		const second = await formatItems(store, {
			items: [JOURNAL_ITEM],
			style: "editable",
			locale: "en-US",
			mode: "bibliography",
			formats: ["text"],
			engine: "hayagriva",
		});
		expect(second.text).toContain("PREFIX-TWO-UPDATED");
		expect(second.text).not.toContain("PREFIX-ONE");
	});
});

describe("cross-engine parity sanity check (citeproc vs hayagriva)", () => {
	const engines: CiteEngine[] = ["citeproc", "hayagriva"];
	const formats: CiteFormat[] = ["html", "text", "rtf"];

	for (const style of ["apa", "vancouver"] as const) {
		test(`${style}: both engines format rich multi-type dataset in bibliography and citation modes`, async () => {
			expect(isHayagrivaAvailable()).toBe(true);
			const store = new StyleStore(tempDir(), mockFetch);

			const bibOut = {} as Record<CiteEngine, Record<CiteFormat, string | undefined>>;
			const citOut = {} as Record<CiteEngine, Record<CiteFormat, string | undefined>>;

			for (const engine of engines) {
				bibOut[engine] = await formatItems(store, {
					items: RICH_DATASET,
					style,
					locale: "en-US",
					mode: "bibliography",
					formats,
					engine,
				});
				citOut[engine] = await formatItems(store, {
					items: RICH_DATASET,
					style,
					locale: "en-US",
					mode: "citation",
					formats,
					engine,
				});
			}

			for (const engine of engines) {
				const bib = bibOut[engine];
				const cit = citOut[engine];

				// Non-empty outputs across all formats
				for (const f of formats) {
					expect(bib[f]).toBeDefined();
					expect(bib[f]!.trim().length).toBeGreaterThan(0);
					expect(cit[f]).toBeDefined();
					expect(cit[f]!.trim().length).toBeGreaterThan(0);
				}

				// Structural HTML & RTF checks on bibliography
				expect(bib.html).toContain('<div class="csl-bib-body">');
				const entryMatches = bib.html!.match(/<div class="csl-entry">/g) ?? [];
				expect(entryMatches.length).toBe(RICH_DATASET.length);
				expect(bib.rtf!.startsWith("{\\rtf1\\ansi")).toBe(true);
				expect(bib.rtf!.endsWith("}")).toBe(true);

				// Inline markup & HTML entity escaping preserved (citeproc emits &#38;, hayagriva emits &amp;)
				expect(bib.html).toMatch(/&(amp|#38);/);
				expect(bib.html).toContain("<i>in vitro</i>");
				expect(bib.html).toContain("<i>E. coli</i>");

				// Key metadata present in plain text bibliography for every item type
				const text = bib.text!;
				for (const needle of [
					"Smith",
					"Jones",
					"2020",
					"Enhanced recovery after surgery in liver transplantation",
					"10.1000/xyz123",
					"Schwartz",
					"2019",
					"Principles of Surgery",
					"Patel",
					"2021",
					"Cellular pathways in oncology",
					"Chen",
					"2022",
					"Scaling citation engines",
					"10.1000/conf2022",
					"World Health Organization",
					"2023",
					"Global health guidelines",
					"Garcia",
					"2024",
					"Alpha & omega",
					"in vitro",
					"E. coli",
				]) {
					expect(text).toContain(needle);
				}

				// Citation sanity checks
				if (style === "apa") {
					for (const author of ["Smith", "Schwartz", "Patel", "Chen", "World Health Organization", "Garcia"]) {
						expect(cit.text).toContain(author);
					}
					for (const year of ["2019", "2020", "2021", "2022", "2023", "2024"]) {
						expect(cit.text).toContain(year);
					}
				} else {
					expect(cit.text).toContain("1");
					expect(cit.text).toContain("6");
				}
			}
		});
	}
});
