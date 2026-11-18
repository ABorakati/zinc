import { afterAll, beforeAll, describe, expect, setDefaultTimeout, test } from "bun:test";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createZoteroGlobal } from "./index";
import { makeTestHost, type TestHost } from "./testkit";
import { ZINC_SEARCH_TRANSLATOR_ID, ZINC_WEB_TRANSLATOR_ID } from "./translate";

// A real core on a throwaway database. Nothing here uses the network: lookups are only tried for what the library already holds or
// what the core refuses before it fetches; the web translation goes to a loopback server.
// the first call of the core reads the metadata header of every vendored translator, which takes a while on a cold disk
setDefaultTimeout(120_000);
let t: TestHost;
let Z: any;
let server: ReturnType<typeof Bun.serve>;
let baseUrl: string;

const BIB = `@article{smith2020, title={Round trip of a record}, author={Smith, Jane and Doe, John}, journal={Journal of Tests}, year={2020}, doi={10.9999/zn.translate.1}}

@book{lee2019, title={A second record}, author={Lee, Kim}, publisher={Press}, year={2019}}
`;

beforeAll(async () => {
	server = Bun.serve({
		port: 0,
		hostname: "127.0.0.1",
		fetch: () =>
			new Response(
				`<html><head><title>Loopback page</title><meta name="citation_title" content="Loopback article"><meta name="citation_author" content="Roe, Rae"><meta name="citation_publication_date" content="2021/02/03"></head><body>x</body></html>`,
				{ headers: { "Content-Type": "text/html" } },
			),
	});
	baseUrl = `http://127.0.0.1:${server.port}/page`;
	t = await makeTestHost();
	Z = createZoteroGlobal(t.host);
	await Z.initializationPromise;
});
afterAll(() => {
	server.stop(true);
	t.close();
});

const importBib = async (collections?: number[]) => {
	const tr = new Z.Translate.Import();
	tr.setString(BIB);
	return (await tr.translate({ libraryID: 1, collections })) as any[];
};

describe("Zotero.Translators", () => {
	test("lists the core's import and export translators", async () => {
		const imp = await Z.Translators.getAllForType("import");
		const exp = await Z.Translators.getAllForType("export");
		expect(imp.map((x: any) => x.label)).toContain("BibTeX");
		expect(exp.map((x: any) => x.label)).toContain("BibTeX");
		expect(exp.every((x: any) => x.translatorType & 2)).toBe(true);
		const bib = exp.find((x: any) => x.label === "BibTeX");
		expect((await Z.Translators.get(bib.translatorID)).label).toBe("BibTeX");
		expect(await Z.Translators.get("no-such-id")).toBe(false);
		const all = await Z.Translators.getAll();
		expect(all.length).toBeGreaterThanOrEqual(imp.length);
		expect((await Z.Translators.getAllForType("search")).map((x: any) => x.translatorID)).toEqual([ZINC_SEARCH_TRANSLATOR_ID]);
		await expect(Z.Translators.getAllForType("nope")).rejects.toThrow("Unknown translator type");
		await expect(bib.getCode()).rejects.toThrow("not supported in Zinc");
	});
});

describe("Zotero.Translate.Import", () => {
	test("setString imports through the core into a collection and reports items", async () => {
		const col = new Z.Collection({ name: "Imported here" });
		await col.saveTx();
		const tr = new Z.Translate.Import();
		const seen: string[] = [];
		const events: string[] = [];
		tr.setHandler("itemDone", (_t: unknown, item: any, json: any) => {
			seen.push(item.getField("title"));
			expect(json.title).toBe(item.getField("title"));
		});
		tr.setHandler("done", (_t: unknown, ok: boolean) => events.push(`done:${ok}`));
		tr.setString(BIB);
		const translators = await tr.getTranslators();
		expect(translators).toHaveLength(1);
		expect(tr.setTranslator(translators)).toBe(true);
		const notified: string[] = [];
		const id = Z.Notifier.registerObserver({ notify: (e: string, ty: string) => void notified.push(`${e}:${ty}`) }, ["item"]);
		const items = await tr.translate({ libraryID: 1, collections: [col.id] });
		Z.Notifier.unregisterObserver(id);
		expect(items).toHaveLength(2);
		expect(seen.sort()).toEqual(["A second record", "Round trip of a record"]);
		expect(events).toEqual(["done:true"]);
		expect(items.every((i: any) => i.inCollection(col.id))).toBe(true);
		expect(items.map((i: any) => i.getCreators().length).sort()).toEqual([1, 2]);
		expect(notified).toContain("add:item");
		// it is really in the core
		const list = await t.api("GET", `/items?collection=${col.key}`);
		expect(list.total).toBe(2);
		// importing the same file again skips the DOI the library already has
		const again = new Z.Translate.Import();
		again.setString(BIB);
		const second = await again.translate({ libraryID: 1 });
		expect(again.skipped).toBe(1);
		expect(second).toHaveLength(1);
	});

	test("setLocation reads a file inside the plugin data folder, refuses one outside", async () => {
		const file = join(t.workDir, "data", "in.ris");
		writeFileSync(file, "TY  - JOUR\nTI  - Location record\nAU  - Poe, Ed\nPY  - 2018\nER  - \n");
		const tr = new Z.Translate.Import();
		tr.setLocation(Z.File.pathToFile(file));
		const items = await tr.translate({ libraryID: 1 });
		expect(items.map((i: any) => i.getField("title"))).toEqual(["Location record"]);
		const bad = new Z.Translate.Import();
		bad.setLocation(join(t.workDir, "..", "outside.ris"));
		await expect(bad.translate({ libraryID: 1 })).rejects.toThrow("outside the plugin folders");
	});

	test("fails cleanly: no input, bad text, libraryID false, group library, wrong translator", async () => {
		const none = new Z.Translate.Import();
		const errors: string[] = [];
		none.setHandler("error", (_t: unknown, e: Error) => errors.push(e.message));
		await expect(none.translate({ libraryID: 1 })).rejects.toThrow("nothing to import");
		expect(errors[0]).toContain("nothing to import");
		const nothing = new Z.Translate.Import();
		nothing.setString("this is not a bibliography");
		await expect(nothing.translate({ libraryID: 1 })).rejects.toThrow();
		const unsaved = new Z.Translate.Import();
		unsaved.setString(BIB);
		await expect(unsaved.translate({ libraryID: false })).rejects.toThrow("not supported in Zinc");
		await expect(unsaved.translate({ libraryID: 7 })).rejects.toThrow("group library");
		const wrong = new Z.Translate.Import();
		wrong.setString(BIB);
		wrong.setTranslator("no-such-id");
		await expect(wrong.translate({ libraryID: 1 })).rejects.toThrow("no-such-id");
		const search = new Z.Translate.Import();
		search.setString(BIB);
		search.setTranslator(ZINC_SEARCH_TRANSLATOR_ID);
		await expect(search.translate({ libraryID: 1 })).rejects.toThrow("is available in Zinc");
	});
});

describe("Zotero.Translate.Export", () => {
	test("setItems + setTranslator(id) fills string and calls done; setLocation writes a file", async () => {
		const items = await Z.Items.getAll(1, true);
		const book = items.find((i: any) => i.getField("title") === "A second record");
		expect(book).toBeTruthy();
		const bibtex = (await Z.Translators.getAllForType("export")).find((x: any) => x.label === "BibTeX");
		const tr = new Z.Translate.Export();
		const done: boolean[] = [];
		tr.setHandler("done", (_t: unknown, ok: boolean) => done.push(ok));
		tr.setItems([book]);
		expect(tr.setTranslator(bibtex.translatorID)).toBe(true);
		tr.setDisplayOptions({ exportCharset: "UTF-8" });
		const out = join(t.workDir, "data", "out", "x.bib");
		tr.setLocation(out);
		await tr.translate();
		expect(done).toEqual([true]);
		expect(tr.string).toContain("A second record");
		expect(tr.string).not.toContain("Round trip");
		expect(readFileSync(out, "utf8")).toBe(tr.string as string);
	});

	test("setCollection and the translator list", async () => {
		const col = Z.Collections.getByLibrary(1).find((c: any) => c.name === "Imported here");
		const tr = new Z.Translate.Export();
		tr.setCollection(col);
		const list = await tr.getTranslators();
		const ris = list.find((x: any) => x.label === "RIS");
		expect(ris).toBeTruthy();
		tr.setTranslator(ris);
		await tr.translate();
		expect(tr.string).toContain("TY  - ");
		expect(tr.string).toContain("Round trip of a record");
		expect(tr.filename).toMatch(/\.ris$/i);
	});

	test("fails cleanly: unsaved item, nothing to export, no translator, outside location", async () => {
		const bibtex = (await Z.Translators.getAllForType("export")).find((x: any) => x.label === "BibTeX");
		const unsaved = new Z.Translate.Export();
		unsaved.setItems([new Z.Item("book")]);
		unsaved.setTranslator(bibtex);
		await expect(unsaved.translate()).rejects.toThrow("unsaved item");
		const empty = new Z.Translate.Export();
		empty.setTranslator(bibtex);
		await expect(empty.translate()).rejects.toThrow("nothing to export");
		const none = new Z.Translate.Export();
		none.setLibraryID(1);
		await expect(none.translate()).rejects.toThrow("No translator set");
		const out = new Z.Translate.Export();
		out.setLibraryID(1);
		out.setTranslator(bibtex);
		out.setLocation(join(t.workDir, "..", "escape.bib"));
		await expect(out.translate()).rejects.toThrow("outside the plugin data folders");
		expect(existsSync(join(t.workDir, "..", "escape.bib"))).toBe(false);
	});
});

describe("Zotero.Translate.Search", () => {
	test("an identifier already in the library gives that item without a lookup", async () => {
		const tr = new Z.Translate.Search();
		tr.setIdentifier({ DOI: "10.9999/ZN.translate.1" });
		const translators = await tr.getTranslators();
		expect(translators.map((x: any) => x.translatorID)).toEqual([ZINC_SEARCH_TRANSLATOR_ID]);
		tr.setTranslator(translators);
		const [item] = await tr.translate({ libraryID: 1, saveAttachments: false });
		expect(item.getField("title")).toBe("Round trip of a record");
		expect(tr.existing).toEqual([item.key]);
	});

	test("libraryID false returns plain item data and leaves the library alone", async () => {
		const before = (await t.api("GET", "/items?limit=100")).total;
		const tr = new Z.Translate.Search();
		tr.setSearch({ itemType: "journalArticle", title: "x", DOI: "10.9999/zn.translate.1" });
		const got: any[] = [];
		tr.setHandler("itemDone", (_t: unknown, item: any) => got.push(item));
		tr.setTranslator(await tr.getTranslators());
		const out = await tr.translate({ libraryID: false });
		expect(out).toHaveLength(1);
		expect(out[0].title).toBe("Round trip of a record");
		expect(out[0].itemType).toBe("journalArticle");
		expect(out[0].key).toBeUndefined();
		expect(out[0].creators.length).toBe(2);
		expect(got).toEqual(out);
		expect((await t.api("GET", "/items?limit=100")).total).toBe(before);
		expect((await t.api("GET", "/items?trash=1")).total).toBe(0);
	});

	test("setIdentifier accepts an array and the legacy translate(libraryID, saveAttachments) form", async () => {
		const tr = new Z.Translate.Search();
		tr.setIdentifier([{ DOI: "10.9999/zn.translate.1" }]);
		tr.setTranslator(ZINC_SEARCH_TRANSLATOR_ID);
		const [item] = await tr.translate(1, false);
		expect(item.getField("DOI")).toBe("10.9999/zn.translate.1");
	});

	test("an unrecognised identifier, a title-only search and a missing translator fail cleanly", async () => {
		const bad = new Z.Translate.Search();
		bad.setIdentifier({ DOI: "garbage-not-an-id" });
		const events: string[] = [];
		bad.setHandler("error", (_t: unknown, e: Error) => events.push("error:" + e.message));
		bad.setHandler("done", (_t: unknown, ok: boolean) => events.push(`done:${ok}`));
		bad.setTranslator(await bad.getTranslators());
		await expect(bad.translate({ libraryID: 1 })).rejects.toThrow("not a recognised identifier");
		expect(events[0]).toContain("not a recognised identifier");
		expect(events[1]).toBe("done:false");

		const title = new Z.Translate.Search();
		title.setSearch({ itemType: "book", title: "Only a title" });
		expect(await title.getTranslators()).toEqual([]);
		title.setTranslator(ZINC_SEARCH_TRANSLATOR_ID);
		await expect(title.translate({ libraryID: 1 })).rejects.toThrow("not supported in Zinc");

		// without setTranslator the lookup is the default, since it is the only search translator there is
		const dflt = new Z.Translate.Search();
		dflt.setIdentifier({ DOI: "10.9999/zn.translate.1" });
		expect(await dflt.translate({ libraryID: 1 })).toHaveLength(1);
		const wrong = new Z.Translate.Search();
		wrong.setIdentifier({ DOI: "10.9999/zn.translate.1" });
		wrong.setTranslator(ZINC_WEB_TRANSLATOR_ID);
		await expect(wrong.translate({ libraryID: 1 })).rejects.toThrow("is available in Zinc");
		expect(() => wrong.setSearch(null)).toThrow("needs an item object");
	});
});

describe("Zotero.Translate.Web", () => {
	test("setDocument / setLocation give the core's web translators; a page is translated through the core", async () => {
		const tr = new Z.Translate.Web();
		expect(await tr.getTranslators()).toEqual([]);
		tr.setDocument({ location: { href: baseUrl } });
		const translators = await tr.getTranslators();
		expect(translators.map((x: any) => x.translatorID)).toEqual([ZINC_WEB_TRANSLATOR_ID]);
		tr.setTranslator(translators);
		const result = await tr.translate({ libraryID: 1, saveAttachments: false });
		expect(result).toHaveLength(1);
		expect(result[0].getField("title")).toBe("Loopback article");
		expect(result[0].getCreators()[0].lastName).toBe("Roe");
	});

	test("libraryID false is refused (the core's web route always saves; nothing is created or trashed)", async () => {
		const tr = new Z.Translate.Web();
		tr.setLocation(baseUrl);
		tr.setTranslator(await tr.getTranslators());
		const before = (await t.api("GET", "/items?limit=100")).total;
		const trashed = (await t.api("GET", "/items?trash=1")).total;
		await expect(tr.translate({ libraryID: false })).rejects.toThrow("not supported in Zinc");
		expect((await t.api("GET", "/items?limit=100")).total).toBe(before);
		expect((await t.api("GET", "/items?trash=1")).total).toBe(trashed);
	});

	test("fails cleanly: no page, group library, browser, non-http URL", async () => {
		const none = new Z.Translate.Web();
		none.setTranslator(ZINC_WEB_TRANSLATOR_ID);
		await expect(none.translate({ libraryID: 1 })).rejects.toThrow("no page set");
		const group = new Z.Translate.Web();
		group.setLocation(baseUrl);
		group.setTranslator(ZINC_WEB_TRANSLATOR_ID);
		await expect(group.translate({ libraryID: 9 })).rejects.toThrow("group library");
		expect(() => group.setBrowser({})).toThrow("no hidden browser");
		expect(() => group.setLocation("file:///etc/passwd")).toThrow("http(s) URL");
		expect(() => new Z.Translate.Import().setDocument({})).toThrow("only a web translation");
	});
});

describe("Zotero.Translate", () => {
	test("internals of Zotero's own translation are absent, with a plain undefined", () => {
		expect(Z.Translate.ItemSaver).toBeUndefined();
		expect(typeof Z.Translate.Search).toBe("function");
		expect(Z.Translators).toBeTruthy();
	});
	test("handlers can be removed and cleared", async () => {
		const tr = new Z.Translate.Import();
		const calls: string[] = [];
		const h = () => void calls.push("h");
		tr.setHandler("done", h);
		tr.removeHandler("done", h);
		tr.setHandler("done", () => void calls.push("kept"));
		tr.clearHandlers("done");
		tr.setString("TY  - JOUR\nTI  - Handlers\nER  - \n");
		await tr.translate({ libraryID: 1 });
		expect(calls).toEqual([]);
	});
});
