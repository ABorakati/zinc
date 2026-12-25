// The controller against the in-memory host: numbering, refresh after a library edit, style change, cursor view, edit/delete,
// merge/split, bibliography editor, unlink, note conversion, delayed updates, manual edits.
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { App, DELAYED_BIBLIOGRAPHY_NOTICE, type ModifiedChoice, DELAY_PROMPT_TIMEOUT_MS, buildSearchArgs, changesFromEntries } from "../src/app";
import { buildItemCode, isHandEdited, parseFieldCode, parsePrefsXml, uriToKey } from "../src/fields";
import type { Host } from "../src/host";
import { SAMPLE_ITEMS, createMockHost } from "./mock";

const FIX = join(import.meta.dir, "..", "..", "shared", "fixtures", "cite");
const read = (f: string) => readFileSync(join(FIX, f), "utf8");

function setup(prefsXml: string | null = null) {
	const items = structuredClone(SAMPLE_ITEMS);
	const host = createMockHost({
		items,
		userId: "5106252",
		prefsXml,
		styleXml: async (id) => read(`${id}.csl`),
		localeXml: async (l) => (l === "en-US" ? read("locales-en-US.xml") : null),
	});
	return { items, host, app: new App(host) };
}

const citeData = (code: string) => {
	const p = parseFieldCode(code);
	if (!p || p.kind !== "item") throw new Error("not a citation: " + code);
	return p.data;
};

describe("buildSearchArgs", () => {
	test("as-you-type prefix on the last word, year and DOI shortcuts", () => {
		expect(buildSearchArgs("liver trans")).toEqual({
			match: '{title creators abstract publication tags} : ("liver" "trans"*)',
			limit: 30,
		});
		expect(buildSearchArgs("liver ").match).toBe('{title creators abstract publication tags} : ("liver")');
		expect(buildSearchArgs("smith 2021")).toEqual({
			match: '{title creators abstract publication tags} : ("smith"*)',
			year: 2021,
			limit: 30,
		});
		expect(buildSearchArgs("2021")).toEqual({ year: 2021, limit: 30 });
		expect(buildSearchArgs("https://doi.org/10.1000/tx.2021.001")).toEqual({ doi: "10.1000/tx.2021.001", limit: 30 });
		expect(buildSearchArgs("")).toEqual({ limit: 30 });
		expect(buildSearchArgs('"graft survival"').match).toBe('{title creators abstract publication tags} : ("graft survival")');
		expect(buildSearchArgs("Al-Mansoor").match).toBe('{title creators abstract publication tags} : ("Al Mansoor"*)');
		expect(buildSearchArgs("O'Brien").match).toBe('{title creators abstract publication tags} : ("O Brien"*)');
	});

	test("app.search finds items by author name, title, author + year, and DOI", async () => {
		const { app } = setup();
		await app.init();
		expect((await app.search("Smith")).map((r) => r.key)).toEqual(["AAAA1111"]);
		expect((await app.search("Kovacs")).map((r) => r.key)).toEqual(["CCCC3333"]);
		expect((await app.search("Machine perfusion")).map((r) => r.key)).toEqual(["BBBB2222"]);
		expect((await app.search("Smith 2021")).map((r) => r.key)).toEqual(["AAAA1111"]);
		expect((await app.search("Smith 2019")).map((r) => r.key)).toEqual([]);
		expect((await app.search("10.1000/jh.2019.044")).map((r) => r.key)).toEqual(["BBBB2222"]);
	});
});

describe("App against a mock Word document", () => {
	test("insert two citations (Vancouver numbering), then a bibliography", async () => {
		const { app, host } = setup();
		await app.init();
		const a = (await app.pickFromKey("AAAA1111"))!;
		const b = (await app.pickFromKey("BBBB2222"))!;
		await app.insertCitation([b]);
		await app.insertCitation([a]);
		expect(host.fields.length).toBe(2);
		const c1 = citeData(host.fields[0].code);
		expect(c1.citationItems[0]!.uris).toEqual(["http://zotero.org/users/5106252/items/BBBB2222"]);
		expect(c1.citationItems[0]!.itemData!.title).toContain("Machine perfusion");
		expect(c1.properties.plainCitation).toBe("(1)");
		expect(host.fields[0].text).toBe("(1)");
		expect(host.fields[1].text).toBe("(2)");
		await app.insertBibliography();
		const bib = host.fields.find((f: any) => f.kind === "bibl");
		// Zotero's three lists, and Zinc's fingerprint of what it wrote (to notice a list edited by hand)
		expect(bib.code).toMatch(/^ADDIN ZOTERO_BIBL \{"uncited":\[\],"omitted":\[\],"custom":\[\],"zincText":"\d+:[0-9a-f]{16}"\} CSL_BIBLIOGRAPHY$/);
		const entries = bib.text.split("\r");
		expect(entries.length).toBe(2);
		expect(entries[0]).toContain("Machine perfusion");
		expect(entries[1]).toContain("Outcomes after liver transplantation");
		const prefs = parsePrefsXml(host.prefsXml)!;
		expect(prefs.styleId).toBe("http://www.zotero.org/styles/vancouver");
		expect(prefs.hasBibliography).toBe(true);
		expect(prefs.fieldType).toBe("Field");
	});

	test("refresh picks up library edits and rewrites embedded item data", async () => {
		const { app, host, items } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		await app.insertBibliography();
		items[0]!.title = "Outcomes after liver transplantation: a revised title";
		const r = await app.refreshAll();
		expect(r.updated).toBeGreaterThan(0);
		expect(citeData(host.fields[0].code).citationItems[0]!.itemData!.title).toBe(
			"Outcomes after liver transplantation: a revised title",
		);
		expect(host.fields[1].text).toContain("a revised title");
		const again = await app.refreshAll();
		expect(again.updated).toBe(0); // idempotent
	});

	test("a field code left as old + new by a tracked rewrite is rewritten (cleaned) by the next refresh, once", async () => {
		const { app, host } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		await app.insertBibliography();
		expect((await app.refreshAll()).updated).toBe(0);
		// what the add-in reports for codes with tracked changes inside: the code as it reads accepted, flagged
		const before = host.fields.map((f: any) => f.code);
		for (const f of host.fields) f.tracked = true;
		const r = await app.refreshAll();
		expect(r.updated).toBe(2); // the citation and the bibliography, though their JSON and text are already right
		expect(host.fields.map((f: any) => f.code)).toEqual(before);
		expect(host.fields.every((f: any) => !f.tracked)).toBe(true);
		expect((await app.refreshAll()).updated).toBe(0);
	});

	test("a reference list edited by hand is asked about before it is replaced", async () => {
		const { app, host } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		await app.insertBibliography();
		const list = () => host.fields.find((f: any) => f.kind === "bibl")!;
		list().text += " (my note)";
		const mine = list().text;
		const other = (await app.pickFromKey("BBBB2222"))!;

		// nobody to ask: the text stays and nothing records a choice
		const silent = await app.insertCitation([other]);
		expect(silent.listKept).toBe(true);
		expect(list().text).toBe(mine);
		expect(list().code).not.toContain("zincKeep");

		let asked = 0;
		let keep = true;
		app.askKeepList = () => {
			asked++;
			return keep;
		};
		await app.insertCitation([(await app.pickFromKey("CCCC3333"))!]);
		expect(asked).toBe(1);
		expect(list().text).toBe(mine);
		expect(list().code).toContain('"zincKeep":true');
		// kept: a later citation does not ask
		await app.insertCitation([other]);
		expect(asked).toBe(1);
		expect(list().text).toBe(mine);

		keep = false;
		await app.refreshAll();
		expect(asked).toBe(2);
		expect(list().text).not.toContain("my note");
		expect(list().code).not.toContain("zincKeep");
		expect((await app.refreshAll()).updated).toBe(0);
		expect(asked).toBe(2);
	});

	test("changing the style reformats everything and updates the prefs", async () => {
		const { app, host } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		await app.insertBibliography();
		await app.setStyle("apa", "en-US");
		expect(host.fields[0].text).toBe("(Smith & Haddad, 2021)");
		expect(citeData(host.fields[0].code).properties.plainCitation).toBe("(Smith & Haddad, 2021)");
		expect(parsePrefsXml(host.prefsXml)!.styleId).toBe("http://www.zotero.org/styles/apa");
		expect(host.fields[1].text).toContain("Smith, J., & Haddad, O. (2021)");
	});

	test("locator, prefix, suffix and suppress-author reach the output", async () => {
		const { app, host } = setup();
		await app.init();
		await app.setStyle("apa", "en-US");
		const a = (await app.pickFromKey("AAAA1111"))!;
		Object.assign(a, { locator: "23-25", label: "page", prefix: "see", suffix: "for details" });
		await app.insertCitation([a]);
		expect(host.fields[0].text).toBe("(see Smith & Haddad, 2021, pp. 23–25 for details)");
		const d = citeData(host.fields[0].code).citationItems[0]!;
		expect(d.locator).toBe("23-25");
		expect(d.label).toBe("page");
	});

	test("cursor view shows the abstract and library status; unknown items fall back to the embedded data", async () => {
		const { app, host } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		const cur = await host.call<any>("doc.cursor");
		const v = (await app.describeCitation(cur))!;
		expect(v.items[0]!.inLibrary).toBe(true);
		expect(v.items[0]!.key).toBe("AAAA1111");
		expect(v.items[0]!.abstract).toContain("registry data");
		expect(v.items[0]!.authors).toBe("Smith J, Haddad O");
		expect(v.items[0]!.journal).toBe("Transplantation");
		// the same citation after the item left the library: embedded itemData, no abstract (CSL itemData has none here), not in library
		const gone = JSON.parse(JSON.stringify(citeData(cur.code)));
		gone.citationItems[0].uris = ["http://zotero.org/users/local/zzzz9999/items/ZZZZ9999"];
		const v2 = (await app.describeCitation({ ...cur, code: "ADDIN ZOTERO_ITEM CSL_CITATION " + JSON.stringify(gone) }))!;
		expect(v2.items[0]!.inLibrary).toBe(false);
		expect(v2.items[0]!.key).toBeNull();
		expect(v2.items[0]!.title).toContain("Outcomes after liver transplantation");
		expect(await app.describeCitation({ inField: false })).toBeNull();
	});

	test("edit and delete", async () => {
		const { app, host } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		const cur = await host.call<any>("doc.cursor");
		const { picks, citationID } = (await app.picksFromCitation(cur.code))!;
		picks.push((await app.pickFromKey("BBBB2222"))!);
		await app.updateCitation(cur.ref, citationID, picks);
		const data = citeData(host.fields[0].code);
		expect(data.citationID).toBe(citationID);
		expect(data.citationItems.length).toBe(2);
		expect(host.fields[0].text).toBe("(1,2)");
		await app.deleteCitation({ story: "main", idx: 1 }, citationID);
		expect(host.fields.length).toBe(0);
		expect(uriToKey(data.citationItems[0]!.uris[0]!)).toBe("AAAA1111");
	});

	test("reads and refreshes a document created by Zotero (different style, local URIs)", async () => {
		const zoteroPrefs =
			'<data data-version="3" zotero-version="7.0.3"><session id="mAGnqnH1"/><style id="http://www.zotero.org/styles/apa" locale="en-US" hasBibliography="0" bibliographyStyleHasBeenSet="1"/><prefs><pref name="fieldType" value="Field"/><pref name="automaticJournalAbbreviations" value="false"/><pref name="noteType" value="0"/></prefs></data>';
		const { app, host } = setup(zoteroPrefs);
		await app.init();
		host.fields.push({
			story: "main",
			idx: 1,
			kind: "item",
			start: 0,
			end: 0,
			text: "(old)",
			code: 'ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"q1w2e3r4","properties":{"formattedCitation":"(old)","plainCitation":"(old)","noteIndex":0},"citationItems":[{"id":9,"uris":["http://zotero.org/users/local/abc12345/items/BBBB2222"],"itemData":{"id":9,"type":"article-journal","title":"stale title","author":[{"family":"Chen","given":"Li"}],"issued":{"date-parts":[[2019]]}}}],"schema":"https://github.com/citation-style-language/schema/raw/master/csl-citation.json"} ',
		});
		const r = await app.refreshAll();
		expect(r.style).toBe("apa");
		expect(host.fields[0].text).toBe("(Chen, 2019)");
		const d = citeData(host.fields[0].code);
		expect(d.citationID).toBe("q1w2e3r4");
		expect(d.citationItems[0]!.id).toBe(9); // Zotero's own numeric id is kept
		expect(d.citationItems[0]!.uris[0]).toBe("http://zotero.org/users/local/abc12345/items/BBBB2222"); // URIs untouched
		expect(d.citationItems[0]!.itemData!.title).toContain("Machine perfusion"); // refreshed from the library
	});

	test("duplicated fields with the same citationID stay independent", async () => {
		const { app, host } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		host.fields.push({ ...structuredClone(host.fields[0]), idx: 2 });
		const r = await app.refreshAll();
		expect(r.citations).toBe(2);
		expect(host.fields.map((f: any) => f.text)).toEqual(["(1)", "(1)"]);
	});
});

// ---------------------------------------------------------------- Zotero-plugin parity features

const MINI_NOTE = `<?xml version="1.0" encoding="utf-8"?><style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0"><info><title>Mini note</title><id>http://www.zotero.org/styles/mininote</id><updated>2020-01-01T00:00:00+00:00</updated></info><citation><layout delimiter="; "><text variable="title"/></layout></citation><bibliography><layout><text variable="title"/></layout></bibliography></style>`;

function setupNote(prefsXml: string | null = null) {
	const items = structuredClone(SAMPLE_ITEMS);
	const host = createMockHost({
		items,
		userId: "5106252",
		prefsXml,
		styleXml: async (id) => (id === "mininote" ? MINI_NOTE : read(`${id}.csl`)),
		localeXml: async (l) => (l === "en-US" ? read("locales-en-US.xml") : null),
	});
	return { items, host, app: new App(host) };
}

const pickAll = async (app: App, ...keys: string[]) => Promise.all(keys.map(async (k) => (await app.pickFromKey(k))!));
const biblOf = (host: any) => host.fields.find((f: any) => f.kind === "bibl");

describe("merging adjacent citations on refresh", () => {
	test("touching citations are folded into the first one, duplicates dropped, later fields deleted", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertCitation([a!]); // the same item again: dropped by the merge
		await app.insertCitation([c!]);
		expect(host.fields.length).toBe(4);
		// typed text between the fields (the mock leaves one character): nothing merges
		await app.refreshAll({ merge: true });
		expect(host.fields.length).toBe(4);
		// make them touch
		for (const f of host.fields.slice(1)) f.gap = 0;
		// a plain refresh (the other flows) still leaves them alone
		await app.refreshAll();
		expect(host.fields.length).toBe(4);
		const r = await app.refreshAll({ merge: true });
		expect(r.merged).toBe(3);
		expect(host.fields.length).toBe(1);
		const d = citeData(host.fields[0].code);
		expect(d.citationItems.map((i: any) => uriToKey(i.uris[0]))).toEqual(["AAAA1111", "BBBB2222", "CCCC3333"]);
		expect(host.fields[0].text).toBe("(1–3)");
		expect(d.properties.plainCitation).toBe("(1–3)");
	});

	test("fields in different stories, hand-edited fields and dontUpdate fields never merge", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertCitation([c!]);
		// the second one touches the first but lives in a footnote: never adjacent
		host.fields[1].story = "fn";
		host.fields[1].gap = 0;
		await app.refreshAll({ merge: true });
		expect(host.fields.length).toBe(3);
		// dontUpdate
		host.fields[1].story = "main";
		host.fields[1].gap = 0;
		host.fields[2].gap = 0;
		const d = citeData(host.fields[0].code);
		d.properties.dontUpdate = true;
		host.fields[0].code = buildItemCode(d);
		await app.refreshAll({ merge: true });
		expect(host.fields.length).toBe(2); // the last two merged, the dontUpdate one stayed alone
		expect(citeData(host.fields[0].code).citationItems.length).toBe(1);
		expect(citeData(host.fields[1].code).citationItems.length).toBe(2);
	});

	test("citations in the same footnote merge, in different footnotes they do not", async () => {
		const { app, host } = setupNote();
		await app.init();
		await app.setStyle("mininote", "en-US");
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		expect(host.fields.map((f: any) => f.story)).toEqual(["fn", "fn"]);
		await app.refreshAll({ merge: true });
		expect(host.fields.length).toBe(2); // two notes
		await app.insertCitation([c!]);
		host.fields[1].gap = 0; // B joins A's note
		await app.refreshAll({ merge: true });
		expect(host.fields.length).toBe(2);
		expect(citeData(host.fields[0].code).citationItems.length).toBe(2);
	});
});

describe("splitting a citation", () => {
	test("one citation per item, keeping locator/prefix/suffix, then Refresh merges them back", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		Object.assign(b!, { locator: "12", label: "page", prefix: "see" });
		await app.insertCitation([a!, b!, c!]);
		expect(host.fields.length).toBe(1);
		const before = citeData(host.fields[0].code);
		await app.splitCitation({ story: "main", idx: 1 }, before.citationID);
		expect(host.fields.length).toBe(3);
		expect(host.calls).toContain("doc.insert");
		const parts = host.fields.map((f: any) => citeData(f.code));
		expect(parts.map((p: any) => p.citationItems.length)).toEqual([1, 1, 1]);
		expect(parts.map((p: any) => uriToKey(p.citationItems[0].uris[0]))).toEqual(["AAAA1111", "BBBB2222", "CCCC3333"]);
		expect(new Set(parts.map((p: any) => p.citationID)).size).toBe(3);
		expect(parts[1]!.citationItems[0]!.locator).toBe("12");
		expect(parts[1]!.citationItems[0]!.prefix).toBe("see");
		expect(host.fields.map((f: any) => f.text)).toEqual(["(1)", "(see 2)", "(3)"]);
		// they touch each other now, so Refresh joins them again
		const r = await app.refreshAll({ merge: true });
		expect(r.merged).toBe(2);
		expect(host.fields.length).toBe(1);
		expect(citeData(host.fields[0].code).citationItems.length).toBe(3);
		await expect(app.splitCitation({ story: "main", idx: 1 }, "nope")).rejects.toThrow(); // stale id
	});
});

describe("bibliography editor", () => {
	async function withBib() {
		const t = setup();
		await t.app.init();
		const [a, b] = await pickAll(t.app, "AAAA1111", "BBBB2222");
		await t.app.insertCitation([a!]);
		await t.app.insertCitation([b!]);
		await t.app.insertBibliography();
		return t;
	}

	test("lists cited entries; exclude, custom text and an uncited item are stored the way Zotero stores them", async () => {
		const { app, host } = await withBib();
		let entries = (await app.bibliographyEditor())!;
		expect(entries.length).toBe(2);
		expect(entries.map((e) => e.cslId)).toEqual(["AAAA1111", "BBBB2222"]);
		expect(entries.every((e) => e.cited && !e.omitted && !e.custom && !e.uncited)).toBe(true);
		expect(entries[0]!.uris).toEqual(["http://zotero.org/users/5106252/items/AAAA1111"]);
		expect(entries[0]!.title).toContain("Outcomes");

		// exclude B, rewrite A's text, add the uncited book C
		const c = (await app.pickFromKey("CCCC3333"))!;
		entries[1]!.omitted = true;
		entries[0]!.custom = true;
		entries[0]!.runs = [{ t: "My own " }, { t: "entry", i: 1 }, { t: " é" }];
		const changes = changesFromEntries(entries);
		changes.uncited.push(c.uris);
		await app.saveBibliography(changes);

		const bib = biblOf(host);
		expect(bib.text.split("\r")).toEqual(["My own entry é", expect.stringContaining("Clinical Transplantation Handbook")]);
		const data = parseFieldCode(bib.code);
		if (data?.kind !== "bibl") throw new Error("bibl expected");
		expect(data.data.omitted).toEqual([["http://zotero.org/users/5106252/items/BBBB2222"]]);
		expect(data.data.uncited).toEqual([["http://zotero.org/users/5106252/items/CCCC3333"]]);
		expect(data.data.custom).toEqual([[["http://zotero.org/users/5106252/items/AAAA1111"], "My own {\\i{}entry} \\uc0\\u233{}"]]);
		// the citations in the text are untouched by the bibliography edit
		expect(host.fields[0].text).toBe("(1)");
		expect((await app.refreshAll()).updated).toBe(0); // idempotent

		entries = (await app.bibliographyEditor())!;
		expect(entries.map((e) => [e.cslId, e.omitted, e.custom, e.uncited, e.cited])).toEqual([
			["AAAA1111", false, true, false, true],
			["BBBB2222", true, false, false, true],
			["CCCC3333", false, false, true, false],
		]);
		expect(entries[0]!.runs).toEqual([{ t: "My own " }, { t: "entry", i: 1 }, { t: " é" }]);
		expect(entries[0]!.defaultRuns.map((r) => r.t).join("")).toContain("Outcomes after liver");

		// revert all: back to the defaults (the uncited item stays listed)
		for (const e of entries) {
			e.custom = false;
			e.omitted = false;
		}
		await app.saveBibliography(changesFromEntries(entries));
		const back = parseFieldCode(biblOf(host).code);
		if (back?.kind !== "bibl") throw new Error("bibl expected");
		expect(back.data.omitted).toEqual([]);
		expect(back.data.custom).toEqual([]);
		expect(back.data.uncited.length).toBe(1);
		expect(biblOf(host).text.split("\r").length).toBe(3);
	});

	test("custom text applies only to single-item entries read from a Zotero-written field, and survives a plain refresh", async () => {
		const { app, host } = await withBib();
		const bib = biblOf(host);
		bib.code =
			'ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[["http://zotero.org/users/5106252/items/AAAA1111"]],"custom":[[["http://zotero.org/users/5106252/items/BBBB2222"],"{\\\\i{}Chen}, custom"]]} CSL_BIBLIOGRAPHY';
		await app.refreshAll();
		expect(biblOf(host).text).toBe("Chen, custom");
		expect(biblOf(host).code).toContain('"omitted":[["http://zotero.org/users/5106252/items/AAAA1111"]]'); // the field code is not rewritten by a refresh
		const entries = (await app.bibliographyEditor())!;
		expect(entries.find((e) => e.cslId === "AAAA1111")!.omitted).toBe(true);
		expect(entries.find((e) => e.cslId === "BBBB2222")!.runs).toEqual([{ t: "Chen", i: 1 }, { t: ", custom" }]);
	});

	test("omitting every entry empties the bibliography; no bibliography field -> no editor", async () => {
		const { app, host } = await withBib();
		const entries = (await app.bibliographyEditor())!;
		for (const e of entries) e.omitted = true;
		await app.saveBibliography(changesFromEntries(entries));
		expect(biblOf(host).text).toBe("");
		const t = setup();
		await t.app.init();
		expect(await t.app.bibliographyEditor()).toBeNull();
		await expect(t.app.saveBibliography({ omitted: [] })).rejects.toThrow();
	});
});

describe("adjacent citations and containers", () => {
	test("fields of different containers never merge, even when their positions touch", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		// as LibreOffice reports a table cell and the body text after it
		host.fields[0].container = "cell:Table1:A1";
		host.fields[1].container = "body";
		host.fields[1].gap = 0;
		expect((await app.refreshAll({ merge: true })).merged).toBe(0);
		expect(host.fields.length).toBe(2);
		host.fields[1].container = "cell:Table1:A1";
		expect((await app.refreshAll({ merge: true })).merged).toBe(1);
		expect(host.fields.length).toBe(1);
	});
});

describe("damaged field codes", () => {
	test("a Refresh reports the fields it cannot read", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		host.fields[0].code = host.fields[0].code.slice(0, 80); // truncated JSON
		const seen: unknown[] = [];
		app.onUnreadable = (list) => seen.push(list);
		const r = await app.refreshAll();
		expect(r.citations).toBe(1);
		expect(r.unreadable).toEqual([{ story: "main", idx: 1, kind: "item" }]);
		expect(seen).toEqual([r.unreadable]);
	});
});

describe("formatting stays outside the Word edit", () => {
	/** The app's document actions asked for while an edit was open. */
	function watchEdits(host: Host): string[] {
		const real = host.call.bind(host);
		const inside: string[] = [];
		let depth = 0;
		host.call = (async (method: string, params?: Record<string, unknown>) => {
			if (method === "doc.begin") depth++;
			if (method === "doc.end") depth--;
			if (method === "cite.document" && depth > 0) inside.push(String(params?.action ?? ""));
			return real(method, params);
		}) as typeof host.call;
		return inside;
	}

	test("edit, delete and style change format before doc.begin and still rewrite what changed", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertBibliography();
		const inside = watchEdits(host);

		const first = citeData(host.fields[0].code).citationID;
		await app.updateCitation({ story: "main", idx: 1 }, first, [c!]);
		expect(inside).toEqual([]);
		expect(biblOf(host).text).toContain("Clinical Transplantation Handbook");

		await app.deleteCitation({ story: "main", idx: 1 }, first);
		expect(inside).toEqual([]);
		// the renumbering the first pass reported was written, though the second pass saw no change
		expect(host.fields.filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)"]);
		expect(biblOf(host).text).not.toContain("Clinical Transplantation Handbook");

		await app.setStyle("apa", "en-US");
		expect(inside).toEqual([]);
		expect(host.fields[0].text).toContain("Chen");

		// an inserted citation's place is known only afterwards: one small update, never the whole document
		await app.insertCitation([a!]);
		expect(inside).toEqual(["update"]);
	});
});

describe("unlink citations", () => {
	test("every Zotero field is unlinked (last first), the text stays and the preferences are kept", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertBibliography();
		const texts = host.fields.map((f: any) => f.text);
		const r = await app.unlinkCitations();
		expect(r.unlinked).toBe(3);
		expect(host.fields.length).toBe(0);
		expect(host.unlinked.map((u: any) => u.text)).toEqual([...texts].reverse());
		expect(host.calls.filter((c: string) => c === "doc.unlink").length).toBe(3);
		expect(host.calls).not.toContain("doc.delete");
		expect(parsePrefsXml(host.prefsXml)).not.toBeNull();
		expect((await app.unlinkCitations()).unlinked).toBe(0);
	});
});

describe("document preferences", () => {
	test("note style on/off converts the existing citations, skipping dontUpdate and bibliographies", async () => {
		const { app, host } = setupNote();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertCitation([c!]);
		await app.insertBibliography();
		const frozen = citeData(host.fields[1].code);
		frozen.properties.dontUpdate = true;
		host.fields[1].code = buildItemCode(frozen);
		await app.setStyle("mininote", "en-US");
		expect(host.fields.map((f: any) => [f.kind, f.story])).toEqual([
			["item", "fn"],
			["item", "main"],
			["item", "fn"],
			["bibl", "main"],
		]);
		expect(parsePrefsXml(host.prefsXml)!.noteType).toBe(1);
		expect(host.fields[0].text).toBe("Outcomes after liver transplantation in the United Kingdom");
		expect(citeData(host.fields[0].code).properties.noteIndex).toBe(1);
		// footnotes -> endnotes
		expect(await app.setNoteType(2)).not.toBeNull();
		expect(host.fields.map((f: any) => f.story)).toEqual(["en", "main", "en", "main"]);
		expect(parsePrefsXml(host.prefsXml)!.noteType).toBe(2);
		// a new citation goes where the setting says
		await app.insertCitation([a!]);
		expect(host.fields.filter((f: any) => f.kind === "item").map((f: any) => f.story)).toEqual(["en", "main", "en", "en"]);
		// back to an in-text style: everything moves into the text
		await app.setStyle("vancouver", "en-US");
		expect(host.fields.map((f: any) => f.story)).toEqual(["main", "main", "main", "main", "main"]);
		expect(parsePrefsXml(host.prefsXml)!.noteType).toBe(0);
		expect(host.fields[0].text).toBe("(1)");
		// the style class did not change: no conversion
		const n = host.calls.filter((c: string) => c === "doc.convert").length;
		await app.setStyle("apa", "en-US");
		expect(host.calls.filter((c: string) => c === "doc.convert").length).toBe(n);
		// the note type does nothing for an in-text style
		expect(await app.setNoteType(1)).toBeNull();
	});

	test("a citation in a footnote with the user's own text stays there when the style stops using notes", async () => {
		const { app, host } = setupNote();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.setStyle("mininote", "en-US");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		host.fields[0].ownNoteText = true;
		const r = await app.setStyle("vancouver", "en-US");
		expect(host.fields.map((f) => f.story)).toEqual(["fn", "main"]);
		expect(r.stayedInNotes).toBe(1);
	});

	test("citations moved out of one footnote keep their order", async () => {
		const { app, host } = setupNote();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.setStyle("mininote", "en-US");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		host.fields[1].gap = 0; // B joins A's note
		await app.setStyle("vancouver", "en-US");
		expect(host.fields.map((f) => [f.story, f.text, uriToKey(citeData(f.code).citationItems[0]!.uris![0]!)])).toEqual([
			["main", "(1)", "AAAA1111"],
			["main", "(2)", "BBBB2222"],
		]);
	});

	test("a style change within the same class leaves each citation in the story the user put it in", async () => {
		const { app, host } = setupNote();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		// an in-text style, and the user cited inside a footnote of their own
		host.fields[0].story = "fn";
		await app.setStyle("apa", "en-US");
		expect(host.fields.map((f: any) => f.story)).toEqual(["fn", "main"]);
		expect(host.calls.filter((c: string) => c === "doc.convert")).toEqual([]);
	});

	test("a style change that fails halfway writes no preferences, and trying again moves the rest", async () => {
		const { app, host } = setupNote();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		const real = host.call.bind(host);
		let converts = 0;
		const start = host.calls.length;
		host.call = (async (method: string, params?: Record<string, unknown>) => {
			if (method === "doc.convert" && ++converts === 2) throw new Error("Word refused");
			return real(method, params);
		}) as typeof host.call;
		await expect(app.setStyle("mininote", "en-US")).rejects.toThrow(/Moving citations failed/);
		host.call = real;
		// the preferences are written inside the edit, after the move, so the failure left them as they were
		expect(parsePrefsXml(host.prefsXml)!.noteType).toBe(0);
		const run = host.calls.slice(start);
		expect(run.filter((c: string) => c === "doc.setPrefs").length).toBe(0);
		expect(run.lastIndexOf("doc.end")).toBeGreaterThan(run.indexOf("doc.begin"));
		expect(host.fields.map((f: any) => f.story).sort()).toEqual(["fn", "main"]);
		// a second try converts what is left (it used to see the new class already written and move nothing)
		const before = host.calls.length;
		await app.setStyle("mininote", "en-US");
		expect(host.fields.map((f: any) => f.story)).toEqual(["fn", "fn"]);
		const second = host.calls.slice(before);
		expect(second.indexOf("doc.begin")).toBeLessThan(second.indexOf("doc.setPrefs"));
		expect(second.indexOf("doc.setPrefs")).toBeLessThan(second.lastIndexOf("doc.end"));
		expect(parsePrefsXml(host.prefsXml)!.noteType).toBe(1);
	});

	test("Automatically update citations off: a new or edited citation is formatted alone, Refresh does the rest", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([b!]);
		await app.insertBibliography();
		await app.setAutoUpdate(false);
		expect(parsePrefsXml(host.prefsXml)!.delayCitationUpdates).toBe(true);
		host.calls.length = 0;
		await app.insertCitation([a!]);
		expect(host.fields.filter((f: any) => f.kind === "item").map((f: any) => f.text)).toEqual(["(1)", "(1)"]); // only a standalone preview
		// first delayed edit after up-to-date replaces the bibliography with the notice, leaving existing citation 0 untouched
		expect(biblOf(host).text).toBe(DELAYED_BIBLIOGRAPHY_NOTICE);
		expect(host.fields[2].runs).toEqual([{ t: "(1)", uld: 1 }]);
		expect(citeData(host.fields[2].code).properties.formattedCitation).toBe("\\uldash{(1)}");
		expect(citeData(host.fields[2].code).properties.plainCitation).toBe("(1)");
		// editing is the same (no full doc.fields scan, bibliography is not touched a second time)
		const cur = host.fields[2]; // the new citation (appended after the bibliography)
		const { picks, citationID } = (await app.picksFromCitation(cur.code))!;
		picks.push((await app.pickFromKey("CCCC3333"))!);
		host.calls.length = 0;
		await app.updateCitation({ story: "main", idx: 3 }, citationID, picks);
		expect(host.calls.filter((c: string) => c === "doc.fields").length).toBe(0);
		expect(host.calls.filter((c: string) => c === "doc.set").length).toBe(1);
		expect(host.fields[2].text).toBe("(1,2)");
		expect(host.fields[2].runs).toEqual([{ t: "(1,2)", uld: 1 }]);
		expect(host.fields[0].text).toBe("(1)");
		expect(biblOf(host).text).toBe(DELAYED_BIBLIOGRAPHY_NOTICE);
		// Refresh updates everything, clears dashed underline, and restores the bibliography
		await app.refreshAll();
		expect(host.fields.filter((f: any) => f.kind === "item").map((f: any) => f.text)).toEqual(["(1)", "(2,3)"]);
		expect(host.fields[2].runs?.every((r: any) => !r.uld)).toBe(true);
		expect(citeData(host.fields[2].code).properties.formattedCitation).toBe("(2,3)");
		expect(biblOf(host).text.split("\r").length).toBe(3);
		await app.setAutoUpdate(true);
		expect(parsePrefsXml(host.prefsXml)!.delayCitationUpdates).toBe(false);
	});

	test("fieldType (bookmarks) and automaticJournalAbbreviations are kept as they are", async () => {
		const zot =
			'<data data-version="3" zotero-version="7.0.3"><session id="mAGnqnH1"/><style id="http://www.zotero.org/styles/vancouver" locale="en-US" hasBibliography="0" bibliographyStyleHasBeenSet="1"/><prefs><pref name="fieldType" value="Bookmark"/><pref name="automaticJournalAbbreviations" value="true"/><pref name="noteType" value="0"/></prefs></data>';
		const { app, host } = setup(zot);
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		await app.setStyle("apa", "en-US");
		await app.setAutoUpdate(false);
		const p = parsePrefsXml(host.prefsXml)!;
		expect(p.fieldType).toBe("Bookmark");
		expect(p.automaticJournalAbbreviations).toBe(true);
	});
});

describe("manual edits, custom text and unsorted items", () => {
	test("a citation typed into is kept (dontUpdate) by default and not rewritten again", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		host.fields[0].text = "(my own words)";
		const r = await app.refreshAll();
		expect(r.kept).toBe(1);
		expect(host.fields[0].text).toBe("(my own words)");
		expect(host.fields[1].text).toBe("(2)"); // it still counts for the numbering
		const d = citeData(host.fields[0].code);
		expect(d.properties.dontUpdate).toBe(true);
		expect(d.properties.plainCitation).toBe("(1)");
		const again = await app.refreshAll();
		expect(again.updated).toBe(0);
		expect(again.kept).toBe(0);
	});

	test("overwrite replaces the text; the callback gets the list and decides", async () => {
		const { app, host } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		host.fields[0].text = "(typed)";
		let seen: any[] = [];
		const r = await app.refreshAll({
			onModified: async (list): Promise<"overwrite"> => {
				seen = list;
				return "overwrite";
			},
		});
		expect(seen).toEqual([
			{ ref: { story: "main", idx: 1 }, citationID: citeData(host.fields[0].code).citationID, was: "(1)", now: "(typed)" },
		]);
		expect(host.fields[0].text).toBe("(1)");
		expect(r.kept).toBe(0);
		expect(citeData(host.fields[0].code).properties.dontUpdate).toBeUndefined();
		// not called when nothing was edited
		let called = false;
		await app.refreshAll({ onModified: () => ((called = true), "keep") });
		expect(called).toBe(false);
		// string forms
		host.fields[0].text = "(typed again)";
		await app.refreshAll({ onModified: "overwrite" });
		expect(host.fields[0].text).toBe("(1)");
		host.fields[0].text = "(typed 3)";
		await app.refreshAll({ onModified: () => "keep" });
		expect(host.fields[0].text).toBe("(typed 3)");
	});

	test("editing keeps custom text and unsorted, drops dontUpdate and the cached text", async () => {
		const { app, host } = setup();
		await app.init();
		await app.setStyle("apa", "en-US");
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!, b!]);
		expect(host.fields[0].text).toBe("(Chen, 2019; Smith & Haddad, 2021)"); // the style sorts
		const d = citeData(host.fields[0].code);
		d.properties.unsorted = true;
		d.properties.dontUpdate = true;
		host.fields[0].code = buildItemCode(d);
		host.fields[0].text = "(hand made)";
		const cid = d.citationID;
		const { picks } = (await app.picksFromCitation(host.fields[0].code))!;
		expect(picks.map((p) => p.key)).toEqual(["AAAA1111", "BBBB2222"]);
		await app.updateCitation({ story: "main", idx: 1 }, cid, picks);
		const after = citeData(host.fields[0].code);
		expect(after.properties.unsorted).toBe(true);
		expect(after.properties.dontUpdate).toBeUndefined();
		expect(host.fields[0].text).toBe("(Smith & Haddad, 2021; Chen, 2019)"); // unsorted: the order given
		// custom text: shown as is, still part of the numbering
		after.properties.custom = "see {\\i{}everything}";
		host.fields[0].code = buildItemCode(after);
		await app.refreshAll();
		expect(host.fields[0].text).toBe("see everything");
		expect(citeData(host.fields[0].code).properties.plainCitation).toBe("see everything");
		expect(citeData(host.fields[0].code).properties.formattedCitation).toBe("see {\\i{}everything}");
		await app.updateCitation({ story: "main", idx: 1 }, cid, picks);
		expect(citeData(host.fields[0].code).properties.custom).toBe("see {\\i{}everything}");
		expect(host.fields[0].text).toBe("see everything");
		expect(isHandEdited(citeData(host.fields[0].code).properties, host.fields[0].text)).toBe(false);
		expect(isHandEdited(citeData(host.fields[0].code).properties, "other")).toBe(true);
		// Word returns All Caps text in capitals; that is no edit, and Refresh has nothing to write
		expect(isHandEdited(citeData(host.fields[0].code).properties, "SEE EVERYTHING")).toBe(false);
		expect(isHandEdited(citeData(host.fields[0].code).properties, "SEE NOTHING")).toBe(true);
		host.fields[0].text = "SEE EVERYTHING";
		expect(await app.refreshAll({ onModified: () => "keep" })).toMatchObject({ updated: 0, kept: 0 });
		host.fields[0].text = "see everything";
		// updateCitation refuses a stale reference
		await expect(app.updateCitation({ story: "main", idx: 1 }, "nope", picks)).rejects.toThrow();
	});
});

describe("failure safety (split, edit URIs)", () => {
	test("a split that fails halfway leaves the original citation and no stray fields", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!, b!, c!]);
		const before = host.fields[0].code;
		const id = citeData(before).citationID;
		const real = host.call.bind(host);
		let inserts = 0;
		host.call = (async (method: string, params?: Record<string, unknown>) => {
			if (method === "doc.insert" && ++inserts === 2) throw new Error("Word refused");
			return real(method, params);
		}) as typeof host.call;
		await expect(app.splitCitation({ story: "main", idx: 1 }, id)).rejects.toThrow(/original citation is unchanged/);
		host.call = real;
		expect(host.fields.length).toBe(1);
		expect(host.fields[0].code).toBe(before);
	});

	test("a citation with custom text is not split without the confirmed flag", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!, b!]);
		const data = citeData(host.fields[0].code);
		data.properties.custom = "my own wording";
		host.fields[0].code = buildItemCode(data);
		await expect(app.splitCitation({ story: "main", idx: 1 }, data.citationID)).rejects.toThrow(/Confirm the split/);
		expect(host.fields.length).toBe(1);
		await app.splitCitation({ story: "main", idx: 1 }, data.citationID, { allowProtected: true });
		expect(host.fields.length).toBe(2);
	});

	test("editing a citation keeps the URIs it was written with (a group item stays in its group)", async () => {
		const { app, host } = setup();
		await app.init();
		const [a] = await pickAll(app, "AAAA1111");
		await app.insertCitation([a!]);
		const data = citeData(host.fields[0].code);
		data.citationItems[0]!.uris = ["http://zotero.org/groups/777/items/AAAA1111"];
		host.fields[0].code = buildItemCode(data);
		const res = await app.picksFromCitation(host.fields[0].code);
		expect(res!.picks[0]!.uris).toEqual(["http://zotero.org/groups/777/items/AAAA1111"]);
	});
});

describe("a document with locked Track Changes", () => {
	test("the state reports the lock, and a citation is refused with the reason, nothing written", async () => {
		const host = createMockHost({
			items: structuredClone(SAMPLE_ITEMS),
			userId: "5106252",
			trackingLocked: true,
			styleXml: async (id) => read(`${id}.csl`),
			localeXml: async (l) => (l === "en-US" ? read("locales-en-US.xml") : null),
		});
		const app = new App(host);
		await app.init();
		expect((await app.docState()).trackingLocked).toBe(true);
		const [a] = await pickAll(app, "AAAA1111");
		await expect(app.insertCitation([a!])).rejects.toThrow(/Track Changes is locked/);
		expect((host as any).fields.length).toBe(0);
	});
});

describe("the Bibliography style's format, as Zotero sets it", () => {
	test("sent with the first bibliography write only, recorded in the document preferences, and again after a style change", async () => {
		const { app, host } = setup();
		const sent: unknown[] = [];
		const call = host.call.bind(host);
		(host as any).call = async (method: string, params: any = {}) => {
			if (method === "doc.setMany") for (const it of params.items ?? []) if (it.styleFormat) sent.push(it.styleFormat);
			return call(method, params);
		};
		await app.init();
		const [a] = await pickAll(app, "AAAA1111");
		await app.insertCitation([a!]);
		await app.insertBibliography();
		expect(sent.length).toBe(1);
		expect(sent[0]).toMatchObject({ lineSpacing: expect.any(Number), entrySpacing: expect.any(Number), tabStops: expect.any(Array) });
		expect(parsePrefsXml((host as any).prefsXml)?.bibliographyStyleHasBeenSet).toBe(true);
		await app.refreshAll();
		const [b] = await pickAll(app, "BBBB2222");
		await app.insertCitation([b!]); // the bibliography changes: no style format this time
		expect(sent.length).toBe(1);
		await app.setStyle("apa", "en-US");
		expect(sent.length).toBe(2); // a new style: its format once more
		expect(parsePrefsXml((host as any).prefsXml)?.bibliographyStyleHasBeenSet).toBe(true);
	});
});

describe("field type of a new document", () => {
	test("a host that stores citations as reference marks (LibreOffice) gets fieldType ReferenceMark; Word keeps Field", async () => {
		for (const [fieldType, want] of [
			["ReferenceMark", "ReferenceMark"],
			[undefined, "Field"],
		] as const) {
			const { host, app } = setup();
			const call = host.call.bind(host);
			host.call = async (m: string, p?: Record<string, unknown>) => {
				const r = await call(m, p);
				return m === "host.info" && fieldType ? { ...r, fieldType } : r;
			};
			await app.init();
			await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
			expect(parsePrefsXml(host.prefsXml)!.fieldType).toBe(want);
		}
	});
});

describe("minimal Word field writes (Zotero-parity filtering)", () => {
	test("decouples code writes from runs writes (metadata-only, text-only overwrite, unchanged-text style switch)", async () => {
		const { app, host, items } = setup();
		const written: any[][] = [];
		const real = host.call.bind(host);
		host.call = (async (method: string, params: any = {}) => {
			if (method === "doc.setMany") written.push(params.items ?? []);
			return real(method, params);
		}) as typeof host.call;
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		await app.insertBibliography();

		// metadata-only library edit: Vancouver "(1)" is unchanged, so citation writes code only and bibliography writes runs only
		written.length = 0;
		items[0]!.title = "Revised title for decoupling test";
		await app.refreshAll();
		expect(written.length).toBe(1);
		expect(written[0]!.length).toBe(2);
		expect(written[0]![0].code).toBeDefined();
		expect(written[0]![0].runs).toBeUndefined();
		expect(written[0]![1].runs).toBeDefined();
		// the list reads differently now, so its code takes the new fingerprint
		expect(written[0]![1].code).toContain('"zincText":');

		// text-only overwrite: field code already matches, so only runs are rewritten
		written.length = 0;
		host.fields[0].text = "(typed by hand)";
		await app.refreshAll({ onModified: "overwrite" });
		expect(written.length).toBe(1);
		expect(written[0]!.length).toBe(1);
		expect(written[0]![0].runs).toBeDefined();
		expect(written[0]![0].code).toBeUndefined();

		// style switch that produces the same citation text: forces runs reset, skips unchanged field code
		written.length = 0;
		await app.setStyle("vancouver", "");
		expect(written.length).toBe(1);
		expect(written[0]![0].runs).toBeDefined();
		expect(written[0]![0].code).toBeUndefined();
		expect(written[0]![1].runs).toBeDefined();
		expect(written[0]![1].code).toBeUndefined();
	});

	test("harmless key-order differences in itemData and properties do not trigger code rewrites", async () => {
		const { app, host } = setup();
		await app.init();
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		const d = citeData(host.fields[0].code);
		const rev = (o: Record<string, unknown>) => Object.fromEntries(Object.entries(o).reverse());
		d.properties = rev(d.properties) as typeof d.properties;
		const itemData = d.citationItems[0]!.itemData!;
		d.citationItems[0]!.itemData = rev(itemData) as typeof itemData;
		host.fields[0].code = buildItemCode(d);
		const r = await app.refreshAll();
		expect(r.updated).toBe(0);
	});

	test("insert, edit and delete only write changed/touched fields and skip unchanged bibliography", async () => {
		const { app, host } = setup();
		const written: any[][] = [];
		const real = host.call.bind(host);
		host.call = (async (method: string, params: any = {}) => {
			if (method === "doc.setMany") written.push(params.items ?? []);
			return real(method, params);
		}) as typeof host.call;
		await app.init();
		await app.setStyle("apa", "en-US");
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertBibliography();

		// warm session: citing an already-cited item in APA writes only the 1 new citation (existing citations and bibliography untouched)
		written.length = 0;
		await app.insertCitation([a!]);
		expect(written.length).toBe(1);
		expect(written[0]!.length).toBe(1);
		expect(written[0]![0].ref.kind).toBe("item");

		// cold session (e.g. opened Zotero-authored doc with different itemData key order): still writes only the 1 new citation
		for (const f of host.fields) {
			if (f.kind !== "item") continue;
			const d = citeData(f.code);
			const itemData = d.citationItems[0]!.itemData!;
			d.citationItems[0]!.itemData = Object.fromEntries(Object.entries(itemData).reverse()) as typeof itemData;
			f.code = buildItemCode(d);
		}
		const fresh = new App(host);
		await fresh.init();
		written.length = 0;
		await fresh.insertCitation([b!]);
		expect(written.length).toBe(1);
		expect(written[0]!.length).toBe(1);

		// deleting a duplicate citation leaves all remaining citations and the bibliography unchanged (0 doc.setMany writes)
		const lastCit = host.fields.filter((f: any) => f.kind === "item").at(-1);
		const lastCid = citeData(lastCit.code).citationID;
		written.length = 0;
		await fresh.deleteCitation({ story: lastCit.story, idx: lastCit.idx }, lastCid);
		expect(written.length).toBe(0);

		// updateCitation does one scan, no separate doc.set, and writes code only when visible text is unchanged
		const v = setup();
		const vWritten: any[][] = [];
		const vReal = v.host.call.bind(v.host);
		v.host.call = (async (method: string, params: any = {}) => {
			if (method === "doc.setMany") vWritten.push(params.items ?? []);
			return vReal(method, params);
		}) as typeof v.host.call;
		await v.app.init();
		const [va, vb] = await pickAll(v.app, "AAAA1111", "BBBB2222");
		await v.app.insertCitation([va!]);
		await v.app.insertCitation([vb!]);
		const cid1 = citeData(v.host.fields[0].code).citationID;
		const editedPick = (await v.app.pickFromKey("AAAA1111"))!;
		editedPick.locator = "42";
		v.host.calls.length = 0;
		vWritten.length = 0;
		await v.app.updateCitation({ story: "main", idx: 1 }, cid1, [editedPick]);
		expect(v.host.calls.filter((c: string) => c === "doc.fields").length).toBe(1);
		expect(v.host.calls.filter((c: string) => c === "doc.state").length).toBe(1);
		expect(v.host.calls.filter((c: string) => c === "doc.set").length).toBe(0);
		expect(vWritten.length).toBe(1);
		expect(vWritten[0]!.length).toBe(1);
		expect(vWritten[0]![0].code).toBeDefined();
		expect(vWritten[0]![0].runs).toBeUndefined();
		expect(citeData(v.host.fields[0].code).citationItems[0]!.locator).toBe("42");
	});

	test("an insert between citations reads the fields once and renumbers the later ones; a change made meanwhile is read again", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!], { at: async () => 10 });
		await app.insertCitation([b!], { at: async () => 60 });
		await app.insertBibliography();
		const reads = () => host.calls.filter((m: string) => m === "doc.fields").length;
		const shown = () => host.fields.filter((f: any) => f.kind === "item").map((f: any) => f.text);

		host.calls.length = 0;
		await app.insertCitation([c!], { at: async () => 30 });
		expect(reads()).toBe(1);
		expect(shown()).toEqual(["(1)", "(2)", "(3)"]);
		expect((await app.refreshAll()).updated).toBe(0);

		// the user deletes the first citation while Zinc formats
		const real = host.call.bind(host);
		let deleted = false;
		host.call = (async (method: string, params: any = {}) => {
			if (method === "doc.begin" && !deleted) deleted = !!host.fields.shift();
			return real(method, params);
		}) as typeof host.call;
		host.calls.length = 0;
		await app.insertCitation([a!], { at: async () => 40 });
		expect(reads()).toBe(2);
		expect(shown()).toEqual(["(1)", "(2)", "(3)"]);
		expect((await app.refreshAll()).updated).toBe(0);
	});

	test("a split reads the fields once and keeps the citations after it in place; a change made meanwhile is read again", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!, b!, c!]);
		await app.insertCitation([c!]);
		await app.insertBibliography();
		const reads = () => host.calls.filter((m: string) => m === "doc.fields").length;
		const shown = () => host.fields.filter((f: any) => f.kind === "item").map((f: any) => f.text);
		const id = (i: number) => citeData(host.fields[i].code).citationID;

		host.calls.length = 0;
		await app.splitCitation({ story: "main", idx: 1 }, id(0));
		expect(reads()).toBe(1);
		expect(shown()).toEqual(["(1)", "(2)", "(3)", "(3)"]);
		expect((await app.refreshAll()).updated).toBe(0);

		await app.insertCitation([c!, a!]);
		// the user deletes the citation before it while Zinc formats
		const real = host.call.bind(host);
		let deleted = false;
		host.call = (async (method: string, params: any = {}) => {
			if (method === "doc.begin" && !deleted) deleted = !!host.fields.splice(3, 1).length;
			return real(method, params);
		}) as typeof host.call;
		const last = host.fields.filter((f: any) => f.kind === "item").at(-1)!;
		const before = shown().length;
		await expect(app.splitCitation({ story: "main", idx: last.idx }, citeData(last.code).citationID)).rejects.toThrow();
		expect(shown().length).toBe(before - 1); // the split refused: only the user's own deletion shows
	});

	test("a delete reads the fields once and renumbers the citations after it; a change made meanwhile is read again", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		for (const p of [a!, b!, c!, b!]) await app.insertCitation([p]);
		await app.insertBibliography();
		const reads = () => host.calls.filter((m: string) => m === "doc.fields").length;
		const shown = () => host.fields.filter((f: any) => f.kind === "item").map((f: any) => f.text);
		expect(shown()).toEqual(["(1)", "(2)", "(3)", "(2)"]);

		host.calls.length = 0;
		await app.deleteCitation({ story: "main", idx: 1 }, citeData(host.fields[0].code).citationID);
		expect(reads()).toBe(1);
		expect(shown()).toEqual(["(1)", "(2)", "(1)"]);
		expect((await app.refreshAll()).updated).toBe(0);

		// the user deletes the last citation while Zinc formats
		const real = host.call.bind(host);
		let deleted = false;
		host.call = (async (method: string, params: any = {}) => {
			if (method === "doc.begin" && !deleted) deleted = !!host.fields.splice(2, 1).length;
			return real(method, params);
		}) as typeof host.call;
		host.calls.length = 0;
		await app.deleteCitation({ story: "main", idx: 1 }, citeData(host.fields[0].code).citationID);
		expect(reads()).toBe(2);
		expect(shown()).toEqual(["(1)"]);
		expect((await app.refreshAll()).updated).toBe(0);
	});

	test("no duplicate doc.state, doc.setPrefs, or doc.fields in insertBibliography, setStyle, and saveBibliography", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);

		host.calls.length = 0;
		await app.insertBibliography();
		expect(host.calls.filter((c: string) => c === "doc.fields").length).toBe(1);
		expect(host.calls.filter((c: string) => c === "doc.state").length).toBe(1);
		expect(host.calls.filter((c: string) => c === "doc.setPrefs").length).toBe(1);

		// bibliography already exists and is up to date: one scan, one state read, no writes
		host.calls.length = 0;
		await app.insertBibliography();
		expect(host.calls.filter((c: string) => c === "doc.fields").length).toBe(1);
		expect(host.calls.filter((c: string) => c === "doc.state").length).toBe(1);
		expect(host.calls.filter((c: string) => c === "doc.setPrefs").length).toBe(0);
		expect(host.calls.filter((c: string) => c === "doc.setMany").length).toBe(0);

		host.calls.length = 0;
		await app.setStyle("apa", "en-US");
		expect(host.calls.filter((c: string) => c === "doc.state").length).toBe(1);
		expect(host.calls.filter((c: string) => c === "doc.setPrefs").length).toBe(1);

		const entries = (await app.bibliographyEditor())!;
		entries[1]!.omitted = true;
		host.calls.length = 0;
		await app.saveBibliography(changesFromEntries(entries));
		expect(host.calls.filter((c: string) => c === "doc.fields").length).toBe(1);
		expect(host.calls.filter((c: string) => c === "doc.set").length).toBe(0);
		expect(host.calls.filter((c: string) => c === "doc.setMany").length).toBe(1);
	});
});

describe("delayed citation updates (Zotero parity)", () => {
	test("delayed insert writes one field with uld: 1 and no doc.fields scan; Refresh clears uld even when text is unchanged", async () => {
		const { app, host } = setup();
		await app.init();
		await app.setStyle("apa", "en-US");
		await app.setAutoUpdate(false);
		const [a] = await pickAll(app, "AAAA1111");

		const insertedParams: any[] = [];
		const setManyItems: any[][] = [];
		const real = host.call.bind(host);
		host.call = (async (method: string, params: any = {}) => {
			if (method === "doc.insert") insertedParams.push(params);
			if (method === "doc.setMany") setManyItems.push(params.items ?? []);
			return real(method, params);
		}) as typeof host.call;

		host.calls.length = 0;
		await app.insertCitation([a!]);
		expect(host.calls.filter((c: string) => c === "doc.fields").length).toBe(0);
		expect(host.calls.filter((c: string) => c === "doc.set").length).toBe(0);
		expect(host.calls.filter((c: string) => c === "doc.setMany").length).toBe(0);
		expect(insertedParams.length).toBe(1);
		expect(insertedParams[0].runs).toEqual([{ t: "(Smith & Haddad, 2021)", uld: 1 }]);
		const delayedData = citeData(host.fields[0].code);
		expect(delayedData.properties.formattedCitation).toBe("\\uldash{(Smith & Haddad, 2021)}");
		expect(delayedData.properties.plainCitation).toBe("(Smith & Haddad, 2021)");

		// Refresh rewrites runs without uld and strips \uldash even though the visible text "(Smith & Haddad, 2021)" did not change
		const r = await app.refreshAll();
		expect(r.updated).toBe(1);
		expect(setManyItems.length).toBe(1);
		expect(setManyItems[0]![0].runs).toEqual([{ t: "(Smith & Haddad, 2021)" }]);
		expect(host.fields[0].runs).toEqual([{ t: "(Smith & Haddad, 2021)" }]);
		const clearedData = citeData(host.fields[0].code);
		expect(clearedData.properties.formattedCitation).toBe("(Smith & Haddad, 2021)");
		expect(clearedData.properties.plainCitation).toBe("(Smith & Haddad, 2021)");

		// Second Refresh is idempotent
		expect((await app.refreshAll()).updated).toBe(0);
	});

	test("first delayed edit replaces bibliography with the notice once; Refresh restores it; next delayed edit replaces it again", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertBibliography();
		const bibCodeBefore = biblOf(host).code;
		await app.setAutoUpdate(false);

		// First delayed edit replaces the bibliography text with the notice while preserving its field code
		host.calls.length = 0;
		await app.insertCitation([b!]);
		expect(biblOf(host).text).toBe(DELAYED_BIBLIOGRAPHY_NOTICE);
		// the notice is not an edit of the list, so the code stops saying what the list read like
		expect(biblOf(host).code).toBe(bibCodeBefore.replace(/,"zincText":"[^"]*"/, ""));
		expect(host.calls.filter((x: string) => x === "doc.fields").length).toBe(1);
		expect(host.calls.filter((x: string) => x === "doc.set").length).toBe(1);

		// Second delayed edit does not scan fields or touch the bibliography again
		host.calls.length = 0;
		await app.insertCitation([c!]);
		expect(host.calls.filter((x: string) => x === "doc.fields").length).toBe(0);
		expect(host.calls.filter((x: string) => x === "doc.set").length).toBe(0);
		expect(biblOf(host).text).toBe(DELAYED_BIBLIOGRAPHY_NOTICE);

		// Refresh restores the full bibliography
		await app.refreshAll();
		expect(biblOf(host).text).not.toBe(DELAYED_BIBLIOGRAPHY_NOTICE);
		expect(biblOf(host).text.split("\r").length).toBe(3);

		// First delayed edit after Refresh (delete) replaces the bibliography with the notice again
		const lastCit = host.fields.filter((f: any) => f.kind === "item").at(-1);
		const lastCid = citeData(lastCit.code).citationID;
		host.calls.length = 0;
		await app.deleteCitation({ story: lastCit.story, idx: lastCit.idx }, lastCid);
		expect(biblOf(host).text).toBe(DELAYED_BIBLIOGRAPHY_NOTICE);
		expect(host.calls.filter((x: string) => x === "doc.setMany").length).toBe(0);
		// Refresh restores the 2 remaining entries
		await app.refreshAll();
		expect(biblOf(host).text.split("\r").length).toBe(2);
	});

	test("delayed delete, split, and edit with code hint avoid full scans and mark split parts with uld: 1", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!, c!]);
		expect(host.fields.map((f: any) => f.text)).toEqual(["(1)", "(2,3)"]);
		await app.setAutoUpdate(false);

		// Split in delayed mode: each split field gets standalone dashed preview, no doc.fields scan, citation 0 untouched
		const multi = host.fields[1];
		const multiCid = citeData(multi.code).citationID;
		host.calls.length = 0;
		await app.splitCitation({ story: "main", idx: 2 }, multiCid, { code: multi.code, text: multi.text });
		expect(host.calls.filter((x: string) => x === "doc.fields").length).toBe(0);
		expect(host.fields.length).toBe(3);
		expect(host.fields.map((f: any) => f.text)).toEqual(["(1)", "(1)", "(1)"]);
		expect(host.fields[1].runs).toEqual([{ t: "(1)", uld: 1 }]);
		expect(host.fields[2].runs).toEqual([{ t: "(1)", uld: 1 }]);
		expect(citeData(host.fields[1].code).properties.formattedCitation).toBe("\\uldash{(1)}");
		expect(citeData(host.fields[2].code).properties.formattedCitation).toBe("\\uldash{(1)}");

		// Edit citation 0 with { code } hint even while cursor is elsewhere: zero doc.fields and zero doc.cursor scans
		const firstCode = host.fields[0].code;
		const firstCid = citeData(firstCode).citationID;
		const editedA = (await app.pickFromKey("AAAA1111"))!;
		editedA.locator = "9";
		host.calls.length = 0;
		await app.updateCitation({ story: "main", idx: 1 }, firstCid, [editedA], { code: firstCode });
		expect(host.calls.filter((x: string) => x === "doc.fields").length).toBe(0);
		expect(host.calls.filter((x: string) => x === "doc.cursor").length).toBe(0);
		expect(host.fields[0].runs).toEqual([{ t: "(1)", uld: 1 }]);

		// Delete citation 0 in delayed mode: zero doc.fields scan, remaining split citations stay untouched until Refresh
		host.calls.length = 0;
		await app.deleteCitation({ story: "main", idx: 1 }, firstCid);
		expect(host.calls.filter((x: string) => x === "doc.fields").length).toBe(0);
		expect(host.fields.length).toBe(2);
		expect(host.fields.map((f: any) => f.text)).toEqual(["(1)", "(1)"]);

		// Refresh renumbers and clears dashed underlines (and merge: true folds touching split citations)
		await app.refreshAll();
		expect(host.fields.map((f: any) => f.text)).toEqual(["(1)", "(2)"]);
		expect(host.fields.every((f: any) => f.runs?.every((r: any) => !r.uld))).toBe(true);
	});

	test("hand-edited delayed citation is still detected on Refresh", async () => {
		const { app, host } = setup();
		await app.init();
		await app.setAutoUpdate(false);
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		expect(citeData(host.fields[0].code).properties.plainCitation).toBe("(1)");
		host.fields[0].text = "(my manual edit)";
		const r = await app.refreshAll();
		expect(r.kept).toBe(1);
		expect(host.fields[0].text).toBe("(my manual edit)");
		expect(citeData(host.fields[0].code).properties.dontUpdate).toBe(true);
	});

	test("15 s slow-update prompt triggers once per session and respects 'No', 'Don't ask again', and 'Yes'", async () => {
		const { app, host } = setup();
		await app.init();
		expect(app.delayPromptTimeoutMs).toBe(DELAY_PROMPT_TIMEOUT_MS);
		expect(DELAY_PROMPT_TIMEOUT_MS).toBe(15_000);

		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		let clock = 1_000;
		let stepMs = 1_000; // fast: 1 s per clock read
		app.now = () => (clock += stepMs);
		const prompts: string[] = [];
		app.onSuggestDelayUpdates = (doc) => prompts.push(doc);

		// Fast insert (under 15 s): no prompt
		const fast = await app.insertCitation([a!]);
		expect(fast.suggestDelayUpdates).toBeUndefined();
		expect(prompts.length).toBe(0);

		// Slow update (> 15 s): prompts once
		stepMs = 16_000;
		const slow1 = await app.insertCitation([b!]);
		expect(slow1.suggestDelayUpdates).toBe(true);
		expect(prompts.length).toBe(1);

		// Answering "no" does not persist dontAskDelayCitationUpdates, and does not re-prompt in the same session
		await app.respondDelayPrompt("no");
		expect(parsePrefsXml(host.prefsXml)!.delayCitationUpdates).toBe(false);
		expect(parsePrefsXml(host.prefsXml)!.dontAskDelayCitationUpdates).toBe(false);
		const slow2 = await app.refreshAll();
		expect(slow2.suggestDelayUpdates).toBeUndefined();
		expect(prompts.length).toBe(1);

		// A fresh session (reopened doc) still sees dontAskDelayCitationUpdates=false, so a slow update prompts again
		const app2 = new App(host);
		await app2.init();
		app2.now = () => (clock += 16_000);
		const slowReopen = await app2.refreshAll();
		expect(slowReopen.suggestDelayUpdates).toBe(true);

		// Answering "dontAsk" persists dontAskDelayCitationUpdates=true while keeping automatic updates on
		await app2.respondDelayPrompt("dontAsk");
		const prefsDontAsk = parsePrefsXml(host.prefsXml)!;
		expect(prefsDontAsk.delayCitationUpdates).toBe(false);
		expect(prefsDontAsk.dontAskDelayCitationUpdates).toBe(true);

		// Another fresh session respects dontAskDelayCitationUpdates and never prompts again
		const app3 = new App(host);
		await app3.init();
		app3.now = () => (clock += 20_000);
		const slowAfterDontAsk = await app3.refreshAll();
		expect(slowAfterDontAsk.suggestDelayUpdates).toBeUndefined();

		// Fresh document: answering "yes" turns off automatic updates and sets dontAskDelayCitationUpdates
		const t2 = setup();
		await t2.app.init();
		let c2 = 0;
		t2.app.now = () => (c2 += 16_000);
		const slowYes = await t2.app.insertCitation([(await t2.app.pickFromKey("AAAA1111"))!]);
		expect(slowYes.suggestDelayUpdates).toBe(true);
		await t2.app.respondDelayPrompt("yes");
		const prefsYes = parsePrefsXml(t2.host.prefsXml)!;
		expect(prefsYes.delayCitationUpdates).toBe(true);
		expect(prefsYes.dontAskDelayCitationUpdates).toBe(true);
		// A slow Refresh while delayed mode is already on does not prompt
		const app4 = new App(t2.host);
		await app4.init();
		app4.now = () => (c2 += 20_000);
		expect((await app4.refreshAll()).suggestDelayUpdates).toBeUndefined();
	});

	test("time spent waiting on the hand-edited citation prompt does not trigger the 15 s slow-update prompt", async () => {
		const { app, host } = setup();
		await app.init();
		let clock = 1_000;
		app.now = () => clock;
		await app.insertCitation([(await app.pickFromKey("AAAA1111"))!]);
		host.fields[0].text = "(hand edited)";

		const r = await app.refreshAll({
			onModified: async (): Promise<ModifiedChoice> => {
				// User takes 30 s to answer the confirm dialog; actual update work took 0 ms
				clock += 30_000;
				return "keep";
			},
		});
		expect(r.kept).toBe(1);
		expect(r.suggestDelayUpdates).toBeUndefined();
	});

	test("bibliographyEditor does not advance the live formatter session and cause skipped writes", async () => {
		const { app, host, items } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertBibliography();
		expect(host.fields.filter((f: { kind: string }) => f.kind === "item").map((f: { text: string }) => f.text)).toEqual(["(1)", "(2)"]);

		// Simulate deleting citation 1 directly in Word (leaving citation 2 still showing "(2)"), then opening the bibliography editor
		const firstCid = citeData(host.fields[0].code).citationID;
		await host.call("doc.delete", { ref: { story: "main", idx: 1, kind: "item", cid: firstCid } });
		expect(host.fields.filter((f: { kind: string }) => f.kind === "item").map((f: { text: string }) => f.text)).toEqual(["(2)"]);
		const entries = await app.bibliographyEditor();
		expect(entries?.length).toBe(1);

		// Inserting citation 3 in edit mode must still renumber citation 2 to "(1)" instead of skipping it
		await app.insertCitation([c!]);
		expect(host.fields.filter((f: { kind: string }) => f.kind === "item").map((f: { text: string }) => f.text)).toEqual(["(1)", "(2)"]);

		// Formatting-only bibliography change (same plain text, added italics): opening bibliographyEditor before Refresh must not skip the bibliography rewrite
		const origTitle = items[1]!.title!;
		items[1]!.title = `<i>${origTitle}</i>`;
		await app.bibliographyEditor();
		await app.refreshAll();
		expect(biblOf(host).runs?.some((r: { i?: number; t: string }) => r.i === 1 && r.t.includes(origTitle))).toBe(true);
	});

	test("failed doc.setMany drops the out-of-sync formatter session so the next edit still updates stale citations", async () => {
		const { app, host, items } = setup();
		let failWrites = false;
		const real = host.call.bind(host);
		host.call = (async (method: string, params: Record<string, unknown> = {}) => {
			if (method === "doc.setMany" && failWrites) throw new Error("Simulated write failure");
			return real(method, params);
		}) as typeof host.call;
		await app.init();
		await app.setStyle("apa", "en-US");
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);
		await app.insertBibliography();
		expect(host.fields[0].text).toContain("Smith");

		// Library edit followed by a failed Refresh leaves Word showing "Smith"
		items[0]!.creators = [
			{ creatorType: "author", firstName: "Jane", lastName: "Smyth" },
			{ creatorType: "author", firstName: "Omar", lastName: "Haddad" },
		];
		failWrites = true;
		await expect(app.refreshAll()).rejects.toThrow("Simulated write failure");
		expect(host.fields[0].text).toContain("Smith");

		// Once writes succeed again, an edit-mode insert must still update citation 1 to "Smyth"
		failWrites = false;
		await app.insertCitation([b!]);
		expect(host.fields[0].text).toContain("Smyth");
	});

	test("undoing the first delayed edit restores the bibliography notice on the next delayed edit", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertBibliography();
		await app.setAutoUpdate(false);

		const snapshot = structuredClone(host.fields);
		const origBibText = biblOf(host).text;
		await app.insertCitation([b!]);
		expect(biblOf(host).text).toBe(DELAYED_BIBLIOGRAPHY_NOTICE);

		// Simulate Ctrl+Z in Word: removes the inserted citation and restores the original bibliography text
		host.fields.splice(0, host.fields.length, ...structuredClone(snapshot));
		expect(biblOf(host).text).toBe(origBibText);

		// Next delayed edit detects the field-count change and re-applies the bibliography notice
		await app.insertCitation([c!]);
		expect(biblOf(host).text).toBe(DELAYED_BIBLIOGRAPHY_NOTICE);

		// Subsequent delayed edit without undo still avoids scanning fields or rewriting the bibliography
		host.calls.length = 0;
		await app.insertCitation([a!]);
		expect(host.calls.filter((x: string) => x === "doc.fields").length).toBe(0);
		expect(host.calls.filter((x: string) => x === "doc.set").length).toBe(0);
	});

	test("citation with omitted (undefined) formattedCitation is not skipped in edit mode", async () => {
		const { app, host } = setup();
		await app.init();
		await app.setStyle("apa", "en-US");
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);

		// Strip formattedCitation and plainCitation to undefined (unformatted field, not hand-edited) and stale the visible text
		const d = citeData(host.fields[0].code);
		delete d.properties.formattedCitation;
		delete d.properties.plainCitation;
		host.fields[0].code = buildItemCode(d);
		host.fields[0].text = "(stale)";

		await app.insertCitation([c!]);
		expect(host.fields[0].text).toContain("Smith");
		expect(citeData(host.fields[0].code).properties.formattedCitation).toContain("Smith");
	});

	test("slow doc.fields scan inside updateCitation counts toward the 15 s slow-update prompt", async () => {
		const { app, host } = setup();
		let clock = 1_000;
		const real = host.call.bind(host);
		host.call = (async (method: string, params: Record<string, unknown> = {}) => {
			if (method === "doc.fields") clock += 16_000;
			return real(method, params);
		}) as typeof host.call;
		await app.init();
		const [a, b] = await pickAll(app, "AAAA1111", "BBBB2222");
		await app.insertCitation([a!]);

		// Reset clock and test updateCitation where only doc.fields takes > 15 s
		app.now = () => clock;
		const cid = citeData(host.fields[0].code).citationID;
		const r = await app.updateCitation({ story: "main", idx: 1 }, cid, [b!]);
		expect(r.suggestDelayUpdates).toBe(true);
	});
});

describe("Track Changes deletions during edits", () => {
	const liveItemTexts = (fields: { kind: string; text: string; deleted?: boolean }[]) =>
		fields.filter((f) => f.kind === "item" && !f.deleted).map((f) => f.text);

	test("deleting the middle of three numeric citations with Track Changes on renumbers the third to (2)", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertCitation([c!]);
		await app.insertBibliography();
		expect(liveItemTexts(host.fields)).toEqual(["(1)", "(2)", "(3)"]);

		host.trackChanges = true;
		const secondCid = citeData(host.fields[1].code).citationID;
		await app.deleteCitation({ story: "main", idx: 2 }, secondCid);

		expect(host.fields[1].deleted).toBe(true);
		expect(liveItemTexts(host.fields)).toEqual(["(1)", "(2)"]);
		expect((await app.readFields({ checkTracked: true })).filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)", "(2)"]);
		const bibEntries = biblOf(host).text.split("\r");
		expect(bibEntries.length).toBe(2);
		expect(biblOf(host).text).not.toContain("Machine perfusion");
	});

	test("updateCitation, insertCitation, splitCitation, and saveBibliography ignore tracked-deleted citations", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertCitation([c!]);
		await app.insertBibliography();

		// Simulate a user deleting the middle citation directly in Word with Track Changes on (without refreshing yet)
		host.trackChanges = true;
		host.fields[1].deleted = true;

		// updateCitation on the third citation must drop the tracked-deleted second citation and renumber to (2)
		const thirdCid = citeData(host.fields[2].code).citationID;
		await app.updateCitation({ story: "main", idx: 3 }, thirdCid, [c!, a!]);
		expect(liveItemTexts(host.fields)).toEqual(["(1)", "(1,2)"]);

		// splitCitation must keep ignoring the tracked-deleted citation
		await app.splitCitation({ story: "main", idx: 3 }, thirdCid);
		expect(liveItemTexts(host.fields)).toEqual(["(1)", "(2)", "(1)"]);

		// insertCitation must keep ignoring the tracked-deleted citation
		await app.insertCitation([b!]);
		expect(liveItemTexts(host.fields)).toEqual(["(1)", "(2)", "(1)", "(3)"]);

		// saveBibliography must also read with checkTracked: true so deleted citations do not reappear
		await app.saveBibliography({ omitted: [] });
		expect(liveItemTexts(host.fields)).toEqual(["(1)", "(2)", "(1)", "(3)"]);
	});

	test("delayed delete with Track Changes on marks the bibliography out of date and Refresh renumbers", async () => {
		const { app, host } = setup();
		await app.init();
		const [a, b, c] = await pickAll(app, "AAAA1111", "BBBB2222", "CCCC3333");
		await app.insertCitation([a!]);
		await app.insertCitation([b!]);
		await app.insertCitation([c!]);
		await app.insertBibliography();
		await app.setAutoUpdate(false);

		host.trackChanges = true;
		const secondCid = citeData(host.fields[1].code).citationID;
		await app.deleteCitation({ story: "main", idx: 2 }, secondCid);
		expect(host.fields[1].deleted).toBe(true);
		expect(host.fields[2].text).toBe("(3)");
		expect(biblOf(host).text).toBe(DELAYED_BIBLIOGRAPHY_NOTICE);

		await app.refreshAll();
		expect(liveItemTexts(host.fields)).toEqual(["(1)", "(2)"]);
		expect(biblOf(host).text.split("\r").length).toBe(2);
	});
});
