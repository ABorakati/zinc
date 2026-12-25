// Coverage additions for the sidebar controller against the in-memory host (no Word needed):
// suppress-author, multi-item citations, numeric renumbering on delete/insert, author-year disambiguation (and its undoing
// after a metadata change), ibid./subsequent in a note style and when citations move between body and notes, bibliography
// refresh after metadata/style/removal, tracked footnote citations, and the field codes/prefs Zinc writes vs. what Zotero writes.
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { App } from "../src/app";
import { buildItemCode, parseFieldCode, parsePrefsXml, uriToKey } from "../src/fields";
import { SAMPLE_ITEMS, createMockHost } from "./mock";

const FIX = join(import.meta.dir, "..", "..", "shared", "fixtures", "cite");
const read = (f: string) => readFileSync(join(FIX, f), "utf8");

const IBID_NOTE = `<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0" default-locale="en-US"><info><title>Ibid note</title><id>http://www.zotero.org/styles/ibidnote</id><link href="http://www.zotero.org/styles/ibidnote" rel="self"/><updated>2020-01-01T00:00:00+00:00</updated></info>
<citation><layout suffix="." delimiter="; "><choose>
<if position="ibid-with-locator"><group delimiter=", "><text term="ibid"/><text variable="locator"/></group></if>
<else-if position="ibid"><text term="ibid"/></else-if>
<else-if position="subsequent"><group delimiter=", "><names variable="author"><name form="short"/></names><text variable="title" form="short"/></group></else-if>
<else><group delimiter=", "><names variable="author"><name form="short"/></names><text variable="title" font-style="italic"/></group></else>
</choose></layout></citation>
<bibliography><layout suffix="."><text variable="title"/></layout></bibliography></style>`;

function setup(extra: any[] = [], prefsXml: string | null = null) {
	const items: any[] = structuredClone(SAMPLE_ITEMS);
	items.push(...extra);
	const host = createMockHost({
		items,
		userId: "5106252",
		prefsXml,
		styleXml: async (id) => (id === "ibidnote" ? IBID_NOTE : read(`${id}.csl`)),
		localeXml: async (l) => (l === "en-US" ? read("locales-en-US.xml") : null),
	});
	return { items, host, app: new App(host) };
}

const pickAll = async (app: App, ...keys: string[]) => Promise.all(keys.map(async (k) => (await app.pickFromKey(k))!));
const texts = (host: any, kind = "item") => host.fields.filter((f: any) => f.kind === kind).map((f: any) => f.text);
const citeData = (code: string) => {
	const p = parseFieldCode(code);
	if (!p || p.kind !== "item") throw new Error("not a citation: " + code);
	return p.data;
};

const smith2021 = (key: string, title: string, first: string) => ({
	key,
	itemType: "journalArticle",
	title,
	creators: [{ creatorType: "author", firstName: first, lastName: "Smith" }],
	publicationTitle: "Journal X",
	date: "2021",
});

describe("citation options", () => {
	test("suppress-author drops the author from an author-date citation and is kept in the field code", async () => {
		const { app, host } = setup();
		await app.init();
		await app.setStyle("apa", "en-US");
		const a = (await app.pickFromKey("AAAA1111"))!;
		a.suppressAuthor = true;
		await app.insertCitation([a]);
		expect(host.fields[0].text).toBe("(2021)");
		expect(citeData(host.fields[0].code).citationItems[0]!["suppress-author"]).toBe(true);
		// and it survives a refresh and an edit round trip
		await app.refreshAll();
		expect(host.fields[0].text).toBe("(2021)");
		const cur = await host.call<any>("doc.cursor");
		const { picks } = (await app.picksFromCitation(cur.code))!;
		expect(picks[0]!.suppressAuthor).toBe(true);
	});

	test("one citation with several items: author-date sorts and joins them, numeric collapses the range", async () => {
		const { app, host } = setup();
		await app.init();
		await app.setStyle("apa", "en-US");
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!, b!]);
		expect(host.fields[0].text).toBe("(Chen, 2019; Smith & Haddad, 2021)");
		expect(citeData(host.fields[0].code).citationItems.length).toBe(2);
		await app.setStyle("vancouver", "en-US");
		expect(host.fields[0].text).toBe("(1,2)");
	});
});

describe("numbering and bibliography follow the document", () => {
	test("deleting a numeric citation renumbers the rest, and the bibliography drops the uncited item", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertCitation([c!]);
		await app.insertBibliography();
		expect(texts(host)).toEqual(["(1)", "(2)", "(3)"]);
		const first = citeData(host.fields[0].code);
		await app.deleteCitation({ story: "main", idx: 1 }, first.citationID);
		expect(texts(host)).toEqual(["(1)", "(2)"]);
		const bib = host.fields.find((f: any) => f.kind === "bibl");
		const entries = bib.text.split("\r");
		expect(entries.length).toBe(2);
		expect(bib.text).not.toContain("Outcomes after liver transplantation");
		expect(entries[0]).toContain("Machine perfusion");
	});

	test("a citation inserted before the others takes number 1 and pushes the rest down", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		const c = (await app.pickFromKey("CCCC3333"))!;
		await app.insertCitation([c], { at: async () => 0 });
		const order = host.fields.filter((f: any) => f.kind === "item").map((f: any) => uriToKey(citeData(f.code).citationItems[0]!.uris[0]!));
		expect(order[0]).toBe("CCCC3333");
		expect(texts(host)).toEqual(["(1)", "(2)", "(3)"]);
	});

	test("metadata change refreshes author-date citations and the bibliography; a style change then reformats both", async () => {
		const { app, host, items } = setup();
		await app.init();
		await app.setStyle("apa", "en-US");
		await app.insertCitation([(await app.pickFromKey("BBBB2222"))!]);
		await app.insertBibliography();
		expect(host.fields[0].text).toBe("(Chen, 2019)");
		items[1]!.creators = [{ creatorType: "author", firstName: "Li", lastName: "Wang" }];
		items[1]!.date = "2020";
		const r = await app.refreshAll();
		expect(r.updated).toBeGreaterThan(0);
		expect(host.fields[0].text).toBe("(Wang, 2020)");
		expect((citeData(host.fields[0].code).citationItems[0]!.itemData as any).author[0].family).toBe("Wang");
		expect(host.fields.find((f: any) => f.kind === "bibl").text).toContain("Wang, L. (2020)");
		await app.setStyle("vancouver", "en-US");
		expect(host.fields[0].text).toBe("(1)");
		expect(host.fields.find((f: any) => f.kind === "bibl").text).toMatch(/^\s*1\./);
		expect(parsePrefsXml(host.prefsXml)!.styleId).toBe("http://www.zotero.org/styles/vancouver");
	});
});

describe("author-year disambiguation", () => {
	const extras = () => [smith2021("DDDD4444", "Alpha study of grafts", "Anna"), smith2021("EEEE5555", "Beta study of grafts", "Anna")];

	test("same author and year get year suffixes in the citations and the bibliography, and lose them when the metadata no longer clashes", async () => {
		const { app, host, items } = setup(extras());
		await app.init();
		await app.setStyle("apa", "en-US");
		const [d, e] = await pickAll(app, "DDDD4444", "EEEE5555");
		await app.insertCitation([d!]);
		await app.insertCitation([e!]);
		await app.insertBibliography();
		expect(texts(host)).toEqual(["(Smith, 2021a)", "(Smith, 2021b)"]);
		const bib = host.fields.find((f: any) => f.kind === "bibl").text;
		expect(bib).toContain("2021a");
		expect(bib).toContain("2021b");
		// the second item moves to another year: the suffixes disappear on the next refresh
		items[items.length - 1]!.date = "2022";
		await app.refreshAll();
		expect(texts(host)).toEqual(["(Smith, 2021)", "(Smith, 2022)"]);
		expect(host.fields.find((f: any) => f.kind === "bibl").text).not.toMatch(/202[12][ab]/);
	});

	test("the suffix is decided by the whole document, so citing only one of the pair drops it", async () => {
		const { app, host } = setup(extras());
		await app.init();
		await app.setStyle("apa", "en-US");
		const [d, e] = await pickAll(app, "DDDD4444", "EEEE5555");
		await app.insertCitation([d!]);
		await app.insertCitation([e!]);
		expect(texts(host)[0]).toBe("(Smith, 2021a)");
		const second = citeData(host.fields[1].code);
		await app.deleteCitation({ story: "main", idx: 2 }, second.citationID);
		expect(texts(host)).toEqual(["(Smith, 2021)"]);
	});
});

describe("note styles: ibid./subsequent and moving between body and notes", () => {
	test("consecutive notes for one item read as ibid.; an intervening source makes the next a short form", async () => {
		const { app, host } = setup();
		await app.init();
		await app.setStyle("ibidnote", "en-US");
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertCitation([a!]);
		const items = host.fields.filter((f: any) => f.kind === "item");
		expect(items.every((f: any) => f.story === "fn")).toBe(true);
		const t = items.map((f: any) => f.text);
		expect(t[0]).toContain("Outcomes after liver transplantation"); // full note
		expect(t[1].toLowerCase()).toContain("ibid");
		expect(t[2]).toContain("Machine perfusion");
		expect(t[3].toLowerCase()).not.toContain("ibid"); // another source came between: not ibid.
		expect(t[3]).toContain("Smith"); // short form (subsequent)
		expect(citeData(items[1].code).properties.noteIndex).toBe(2);
	});

	test("ibid. with a locator keeps the locator; deleting the first note turns the next one into a full note", async () => {
		const { app, host } = setup();
		await app.init();
		await app.setStyle("ibidnote", "en-US");
		const a = (await app.pickFromKey("AAAA1111"))!;
		await app.insertCitation([a]);
		const a2 = (await app.pickFromKey("AAAA1111"))!;
		Object.assign(a2, { locator: "12", label: "page" });
		await app.insertCitation([a2]);
		expect(host.fields[1].text.toLowerCase()).toContain("ibid");
		expect(host.fields[1].text).toContain("12");
		await app.deleteCitation({ story: "fn", idx: 1 }, citeData(host.fields[0].code).citationID);
		expect(host.fields.length).toBe(1);
		expect(host.fields[0].text.toLowerCase()).not.toContain("ibid");
		expect(host.fields[0].text).toContain("Outcomes after liver transplantation");
	});

	test("footnotes -> endnotes keep the ibid. chain; going to an in-text style moves every citation to the body and drops ibid.", async () => {
		const { app, host } = setup();
		await app.init();
		await app.setStyle("ibidnote", "en-US");
		const a = (await app.pickFromKey("AAAA1111"))!;
		await app.insertCitation([a]);
		await app.insertCitation([a]);
		await app.setNoteType(2);
		expect(host.fields.map((f: any) => f.story)).toEqual(["en", "en"]);
		expect(host.fields[1].text.toLowerCase()).toContain("ibid");
		await app.setStyle("apa", "en-US");
		expect(host.fields.map((f: any) => f.story)).toEqual(["main", "main"]);
		expect(texts(host)).toEqual(["(Smith & Haddad, 2021)", "(Smith & Haddad, 2021)"]);
		// ...and back to a note style: the note type was reset by the in-text style, so they go to footnotes
		await app.setStyle("ibidnote", "en-US");
		expect(host.fields.every((f: any) => f.story === "fn")).toBe(true);
		expect(host.fields[1].text.toLowerCase()).toContain("ibid");
	});

	test("a footnote citation carrying tracked changes from an older tracked rewrite is cleaned by the next refresh", async () => {
		const { app, host } = setup();
		await app.init();
		await app.setStyle("ibidnote", "en-US");
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		expect((await app.refreshAll()).updated).toBe(0);
		host.fields[0].tracked = true;
		const r = await app.refreshAll();
		expect(r.updated).toBe(1);
		expect(host.fields[0].tracked).toBeFalsy();
		expect(host.fields[0].story).toBe("fn");
	});
});

describe("compatibility with the field codes and preferences real Zotero writes", () => {
	test("a citation Zinc writes has the shape Zotero reads: ADDIN ZOTERO_ITEM CSL_CITATION {json}, schema, uris, itemData, noteIndex", async () => {
		const { app, host } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		const code: string = host.fields[0].code;
		expect(code.startsWith("ADDIN ZOTERO_ITEM CSL_CITATION {")).toBe(true);
		const d = citeData(code) as any;
		expect(d.schema).toBe("https://github.com/citation-style-language/schema/raw/master/csl-citation.json");
		expect(d.citationID).toMatch(/^[A-Za-z0-9]{8}$/);
		expect(d.properties).toMatchObject({ formattedCitation: "(1)", plainCitation: "(1)", noteIndex: 0 });
		expect(d.citationItems[0].uris[0]).toBe("http://zotero.org/users/5106252/items/AAAA1111");
		expect(typeof d.citationItems[0].id).toBe("number");
		expect(d.citationItems[0].itemData.id).toBe(d.citationItems[0].id);
		expect(d.citationItems[0].itemData.type).toBe("article-journal");
		// plain JSON after the prefix: no stray text that would make Zotero's parser fail
		expect(() => JSON.parse(code.slice("ADDIN ZOTERO_ITEM CSL_CITATION ".length))).not.toThrow();
	});

	test("document preferences Zinc writes are Zotero's <data data-version=\"3\"> XML with a session, the style and fieldType", async () => {
		const { app, host } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		await app.insertBibliography();
		const xml = host.prefsXml as string;
		expect(xml.startsWith('<data data-version="3" zotero-version="')).toBe(true);
		expect(xml).toContain("<session id=");
		expect(xml).toContain('<style id="http://www.zotero.org/styles/vancouver"');
		expect(xml).toContain('hasBibliography="1"');
		expect(xml).toContain('<pref name="fieldType" value="Field"/>');
		expect(parsePrefsXml(xml)!.styleId).toBe("http://www.zotero.org/styles/vancouver");
	});

	test("a Zotero-written document (Zotero ids, local URIs, MERGEFORMAT, custom bibliography text) refreshes without losing Zotero's data", async () => {
		const zoteroPrefs =
			'<data data-version="3" zotero-version="7.0.3"><session id="mAGnqnH1"/><style id="http://www.zotero.org/styles/vancouver" locale="en-US" hasBibliography="1" bibliographyStyleHasBeenSet="1"/><prefs><pref name="fieldType" value="Field"/><pref name="automaticJournalAbbreviations" value="true"/><pref name="noteType" value="0"/></prefs></data>';
		const { app, host } = setup([], zoteroPrefs);
		await app.init();
		const zot = {
			citationID: "zXy12345",
			properties: { formattedCitation: "(9)", plainCitation: "(9)", noteIndex: 0 },
			citationItems: [
				{
					id: 9,
					uris: ["http://zotero.org/users/local/abc12345/items/BBBB2222"],
					itemData: { id: 9, type: "article-journal", title: "Machine perfusion for donor liver preservation: a systematic review" },
					locator: "7",
					label: "page",
				},
			],
			schema: "https://github.com/citation-style-language/schema/raw/master/csl-citation.json",
		};
		host.fields.push(
			{ story: "main", idx: 1, kind: "item", start: 0, end: 0, text: "(9)", code: `ADDIN ZOTERO_ITEM CSL_CITATION ${JSON.stringify(zot)}` },
			{
				story: "main",
				idx: 2,
				kind: "bibl",
				start: 0,
				end: 0,
				text: "9. old",
				code: 'ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY',
			},
		);
		await app.refreshAll();
		expect(host.fields[0].text).toBe("(1)"); // renumbered by position, as Zotero would
		const d = citeData(host.fields[0].code) as any;
		expect(d.citationID).toBe("zXy12345");
		expect(d.citationItems[0].id).toBe(9);
		expect(d.citationItems[0].locator).toBe("7");
		expect(d.schema).toBe(zot.schema);
		expect(host.fields[1].code).toStartWith('ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[],"zincText":"');
		expect(host.fields[1].text).toContain("Machine perfusion");
		// Zotero's own prefs (session, automatic abbreviations) are kept
		expect(host.prefsXml).toContain('<session id="mAGnqnH1"/>');
		expect(host.prefsXml).toContain("automaticJournalAbbreviations");
		// and a code written by buildItemCode round-trips through parseFieldCode unchanged
		expect(buildItemCode(citeData(host.fields[0].code))).toBe(host.fields[0].code);
	});

	test("unlinking leaves plain text (as Zotero's Unlink Citations does) and keeps the document preferences", async () => {
		const { app, host } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		await app.insertBibliography();
		const prefs = host.prefsXml;
		const r = await app.unlinkCitations();
		expect(r.unlinked).toBe(2);
		expect(host.fields.length).toBe(0);
		expect(host.unlinked.map((u: any) => u.text)).toContain("(1)");
		expect(host.prefsXml).toBe(prefs);
	});

	test("a wrong hasBibliography preference does no harm in either direction and is corrected on insert", async () => {
		// Case 1: hasBibliography="1" with no bibliography field (e.g. after Ctrl+Z of Insert bibliography)
		const prefsTrue =
			'<data data-version="3" zotero-version="7.0.11"><session id="s1"/><style id="http://www.zotero.org/styles/vancouver" locale="en-US" hasBibliography="1" bibliographyStyleHasBeenSet="0"/><prefs><pref name="fieldType" value="Field"/><pref name="automaticJournalAbbreviations" value="false"/><pref name="noteType" value="0"/></prefs></data>';
		const { app: a1, host: h1 } = setup([], prefsTrue);
		await a1.init();
		const r1 = await a1.insertCitation([(await a1.pickFromKey("AAAA1111"))!]);
		expect(r1.citations).toBe(1);
		expect(r1.bibliographies).toBe(0);
		expect(h1.fields.map((f: any) => f.text)).toEqual(["(1)"]);
		expect(parsePrefsXml(h1.prefsXml)!.hasBibliography).toBe(false);

		// Case 2: hasBibliography="0" while a bibliography field is present in the document
		const { app: a2, host: h2 } = setup();
		await a2.init();
		await a2.insertCitation([(await a2.pickFromKey("AAAA1111"))!]);
		await a2.insertBibliography();
		await h2.call("doc.setPrefs", { xml: h2.prefsXml!.replace('hasBibliography="1"', 'hasBibliography="0"') });
		expect(parsePrefsXml(h2.prefsXml)!.hasBibliography).toBe(false);
		const r2 = await a2.insertCitation([(await a2.pickFromKey("BBBB2222"))!]);
		expect(r2.bibliographies).toBe(1);
		expect(h2.fields.find((f: any) => f.kind === "bibl")!.text).toContain("Machine perfusion");
		expect(parsePrefsXml(h2.prefsXml)!.hasBibliography).toBe(true);
	});
});
