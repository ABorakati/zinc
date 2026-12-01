// Coverage additions for the Office.js host (no real Word; the fake in ./fake-word.ts):
//  - citations/bibliography INSERTED with Track Changes on (tracked insertions, no tracked formatting, mode restored)
//  - REFRESH (setMany/set) with Track Changes on respects the user's own revisions (Added stays Added, Deleted stays Deleted,
//    text typed around the citation is untouched, nothing is accepted or rejected)
//  - citations in footnotes and endnotes, with and without tracking, and moved between body and notes
//  - fields written by real Zotero (`\* MERGEFORMAT`, `CSL_BIBLIOGRAPHY`, unwrapped) read, wrapped and rewritten
import { describe, expect, test } from "bun:test";
import { buildBiblCode, buildItemCode, type CitationData } from "../../../../core/src/cite/docfields";
import type { HostContext } from "../../src/contracts";
import { createDocMethods } from "../../src/host";
import { FakeWordEnv, bodyPlainText, fieldPlainText } from "./fake-word";

function itemCode(cid: string, key = "AAAA1111", plain = "(1)", extra: Partial<CitationData["citationItems"][number]> = {}): string {
	const data: CitationData = {
		citationID: cid,
		properties: { formattedCitation: plain, plainCitation: plain, noteIndex: 0 },
		citationItems: [
			{
				id: 101,
				uris: [`http://zotero.org/users/12345/items/${key}`],
				itemData: { id: 101, type: "article-journal", title: `Study ${key}` },
				...extra,
			},
		],
	};
	return buildItemCode(data);
}

function setup(paragraphs?: string[]) {
	const env = new FakeWordEnv(paragraphs);
	const hostCtx: HostContext = { emit() {} };
	const methods = createDocMethods(hostCtx, { writer: env.writer, word: env.word, office: env.office, debounceMs: 15 });
	const call = <T = any>(name: string, params: Record<string, unknown> = {}): Promise<T> => {
		const fn = methods[name];
		if (!fn) throw new Error(`Missing method ${name}`);
		return fn(params) as Promise<T>;
	};
	return { env, call };
}

const cidOf = (f: { code: string }): string | undefined => /"citationID":"([^"]+)"/.exec(f.code)?.[1];
const refOf = (f: { story: string; idx: number; kind: string; code: string }) => ({ story: f.story, idx: f.idx, kind: f.kind, cid: cidOf(f) });

describe("insert with Track Changes ON", () => {
	test("a new citation is a tracked insertion (Added), is listed as a clean field, and the user's mode is restored", async () => {
		const { env, call } = setup(["Claim. "]);
		env.trackingMode = "TrackAll";
		await call("doc.insert", { kind: "item", code: itemCode("trk1"), runs: [{ t: "(1)" }] });

		expect(env.trackingMode).toBe("TrackAll");
		const ccs = env.ccsInBody(env.mainBody);
		expect(ccs.map((c) => [c.tag, c.trackingState])).toEqual([["ZINC trk1", "Added"]]);
		const listed = await call("doc.fields", { checkTracked: true });
		expect(listed.map((f: any) => [f.kind, cidOf(f), f.text, f.tracked])).toEqual([["item", "trk1", "(1)", false]]);
		expect(env.lastTrackedCount).toBe(0);
	});

	test("a new bibliography under tracking is a tracked insertion with no tracked formatting (no pPrChange/rPrChange)", async () => {
		const { env, call } = setup(["Body. "]);
		env.trackingMode = "TrackAll";
		const end = await call("doc.locate", { end: true });
		await call("doc.insert", {
			kind: "bibl",
			code: buildBiblCode(),
			runs: [{ t: "1. Study A\r2. Study B" }],
			format: { hanging: true, entrySpacing: 1 },
			at: end,
		});
		expect(env.trackingMode).toBe("TrackAll");
		const bibs = env.fieldsInBody(env.mainBody, ["Addin"]).filter((f) => f.code.includes("ZOTERO_BIBL"));
		expect(bibs.length).toBe(1);
		expect(bibs[0]!.cc?.trackingState).toBe("Added");
		expect(env.mainBody.paragraphs.some((p) => p.pPrChange || p.rPrChange)).toBe(false);
		expect((await call("doc.fields", { checkTracked: true })).find((f: any) => f.kind === "bibl").tracked).toBe(false);
	});

	test("insert under TrackMineOnly also restores the mode, and a refused (locked) insert writes nothing", async () => {
		const { env, call } = setup(["Claim. "]);
		env.trackingMode = "TrackMineOnly";
		await call("doc.insert", { kind: "item", code: itemCode("mine1"), runs: [{ t: "(1)" }] });
		expect(env.trackingMode).toBe("TrackMineOnly");

		env.lockTracking(true);
		await expect(call("doc.insert", { kind: "item", code: itemCode("locked1"), runs: [{ t: "(2)" }] })).rejects.toThrow();
		expect((await call("doc.fields", {})).map((f: any) => cidOf(f))).toEqual(["mine1"]);
	});
});

describe("refresh with Track Changes ON respects the user's revisions", () => {
	test("setMany rewrites untracked, leaves Added/Deleted state and surrounding text alone, and restores the mode", async () => {
		const { env, call } = setup(["Intro "]);
		const live = env.addExistingField({ story: "main", code: itemCode("live0001", "AAAA1111", "(1)"), text: "(1)", wrapped: true, ccState: "Normal", leadingGapText: "a " });
		const mine = env.addExistingField({ story: "main", code: itemCode("mine0001", "BBBB2222", "(2)"), text: "(2)", wrapped: true, ccState: "Added", leadingGapText: "b " });
		const gone = env.addExistingField({ story: "main", code: itemCode("gone0001", "CCCC3333", "(3)"), text: "(3)", wrapped: true, ccState: "Deleted", leadingGapText: "c " });
		env.trackingMode = "TrackAll";
		const before = bodyPlainText(env.mainBody);

		const listed = await call("doc.fields", { checkTracked: true });
		// the tracked-deleted citation is no longer part of the document
		expect(listed.map((f: any) => cidOf(f))).toEqual(["live0001", "mine0001"]);
		await call("doc.setMany", {
			items: listed.map((f: any, i: number) => ({
				ref: refOf(f),
				code: itemCode(cidOf(f)!, cidOf(f) === "live0001" ? "AAAA1111" : "BBBB2222", `(${i + 10})`),
				runs: [{ t: `(${i + 10})` }],
			})),
		});

		expect(env.trackingMode).toBe("TrackAll");
		expect(fieldPlainText(live)).toBe("(10)");
		expect(fieldPlainText(mine)).toBe("(11)");
		expect(fieldPlainText(gone)).toBe("(3)"); // never written
		expect(live.cc?.trackingState).toBe("Normal");
		expect(mine.cc?.trackingState).toBe("Added"); // the user's insertion is still a pending revision
		expect(gone.cc?.trackingState).toBe("Deleted"); // the user's deletion is still pending
		expect(live.deletedCode).toBeUndefined();
		expect(mine.deletedCode).toBeUndefined(); // no old+new doubled code
		expect(bodyPlainText(env.mainBody).replace(/\(\d+\)/g, "")).toBe(before.replace(/\(\d+\)/g, ""));
	});

	test("every write sync ran with Track Changes Off and the user's mode came back in its own sync", async () => {
		const { env, call } = setup(["Intro "]);
		env.addExistingField({ story: "main", code: itemCode("sync0001"), text: "(1)", wrapped: true, leadingGapText: "a " });
		env.trackingMode = "TrackAll";
		env.syncHistory = [];
		const [f] = await call("doc.fields", {});
		await call("doc.setMany", { items: [{ ref: refOf(f), code: itemCode("sync0001", "AAAA1111", "(2)"), runs: [{ t: "(2)" }] }] });
		const writes = env.syncHistory.filter((s) => s.fieldWrites > 0);
		expect(writes.length).toBeGreaterThan(0);
		for (const w of writes) expect([w.modeBefore, w.modeAfter]).toEqual(["Off", "Off"]);
		expect(env.syncHistory.at(-1)!.modeAfter).toBe("TrackAll");
	});
});

describe("citations in footnotes and endnotes", () => {
	test("note citations are listed in note order with their note number, in the right story", async () => {
		const { env, call } = setup(["First claim. Second claim. Third claim."]);
		const l1 = await call("doc.locate", { afterText: "First claim." });
		const l2 = await call("doc.locate", { afterText: "Second claim." });
		const l3 = await call("doc.locate", { afterText: "Third claim." });
		await call("doc.insert", { kind: "item", code: itemCode("fn000001"), runs: [{ t: "Smith, Title." }], placement: "footnote", at: l1 });
		await call("doc.insert", { kind: "item", code: itemCode("en000001", "BBBB2222"), runs: [{ t: "Chen, Other." }], placement: "endnote", at: l2 });
		await call("doc.insert", { kind: "item", code: itemCode("fn000002", "CCCC3333"), runs: [{ t: "Ibid." }], placement: "footnote", at: l3 });

		const listed = await call("doc.fields", {});
		expect(listed.map((f: any) => [f.story, cidOf(f), f.text])).toEqual([
			["fn", "fn000001", "Smith, Title."],
			["en", "en000001", "Chen, Other."],
			["fn", "fn000002", "Ibid."],
		]);
		expect(env.footnotes.length).toBe(2);
		expect(env.endnotes.length).toBe(1);
		// footnote numbers count only footnotes
		expect(listed.filter((f: any) => f.story === "fn").map((f: any) => f.note)).toEqual([1, 2]);
	});

	test("with Track Changes on, a note citation is inserted as a tracked insertion and a refresh rewrites it untracked", async () => {
		const { env, call } = setup(["Claim. "]);
		env.trackingMode = "TrackAll";
		await call("doc.insert", { kind: "item", code: itemCode("tfn00001"), runs: [{ t: "Smith, Title." }], placement: "footnote" });
		expect(env.footnotes.length).toBe(1);
		const note = env.footnotes[0]!;
		expect(env.ccsInBody(note.body).map((c) => [c.tag, c.trackingState])).toEqual([["ZINC tfn00001", "Added"]]);

		const [f] = await call("doc.fields", { checkTracked: true });
		expect(f.story).toBe("fn");
		await call("doc.set", { ref: refOf(f), code: itemCode("tfn00001", "AAAA1111", "Ibid."), runs: [{ t: "Ibid." }] });
		const fm = env.fieldsInBody(note.body, ["Addin"])[0]!;
		expect(fieldPlainText(fm)).toBe("Ibid.");
		expect(fm.deletedCode).toBeUndefined();
		expect(env.trackingMode).toBe("TrackAll");
	});

	test("a refresh updates footnote and endnote citations together with body citations (ibid./subsequent text comes from the sidebar)", async () => {
		const { env, call } = setup(["Body "]);
		env.addExistingField({ story: "main", code: itemCode("body0001"), text: "(1)", wrapped: true, leadingGapText: "x " });
		env.addExistingField({ story: "fn", code: itemCode("fnA00001"), text: "Smith, Title.", wrapped: true });
		env.addExistingField({ story: "fn", code: itemCode("fnB00001"), text: "Smith, Title.", wrapped: true });
		env.addExistingField({ story: "en", code: itemCode("enA00001"), text: "Smith, Title.", wrapped: true });
		const listed = await call("doc.fields", { checkTracked: true });
		expect(listed.length).toBe(4);
		await call("doc.setMany", {
			items: listed.map((f: any) => ({
				ref: refOf(f),
				code: itemCode(cidOf(f)!, "AAAA1111", f.story === "main" ? "(1)" : "Ibid."),
				runs: [{ t: f.story === "main" ? "(1)" : "Ibid." }],
			})),
		});
		const after = await call("doc.fields", {});
		expect(after.map((f: any) => [f.story, f.text])).toEqual([
			["main", "(1)"],
			["fn", "Ibid."],
			["fn", "Ibid."],
			["en", "Ibid."],
		]);
	});

	test("moving a citation body -> footnote -> endnote -> body keeps its citationID and code, also with Track Changes on", async () => {
		const { env, call } = setup(["Claim "]);
		const code = itemCode("mov00001");
		await call("doc.insert", { kind: "item", code, text: "(1)" });
		env.trackingMode = "TrackAll";
		const r1 = await call("doc.convert", { ref: { story: "main", idx: 1, kind: "item", cid: "mov00001" }, target: "footnote" });
		expect(r1).toEqual({ ok: true, story: "fn" });
		const r2 = await call("doc.convert", { ref: { story: "fn", idx: 1, kind: "item", cid: "mov00001" }, target: "endnote" });
		expect(r2).toEqual({ ok: true, story: "en" });
		const r3 = await call("doc.convert", { ref: { story: "en", idx: 1, kind: "item", cid: "mov00001" }, target: "inline" });
		expect(r3).toEqual({ ok: true, story: "main" });
		expect(env.trackingMode).toBe("TrackAll");
		const [f] = await call("doc.fields", {});
		expect(cidOf(f)).toBe("mov00001");
		expect(f.code).toBe(code);
	});

	test("unlinking a footnote citation keeps its visible text in the note", async () => {
		const { env, call } = setup(["Claim "]);
		await call("doc.insert", { kind: "item", code: itemCode("unl00001"), runs: [{ t: "Smith, Title." }], placement: "footnote" });
		await call("doc.unlink", { ref: { story: "fn", idx: 1, kind: "item", cid: "unl00001" } });
		expect(await call("doc.fields", {})).toEqual([]);
		expect(bodyPlainText(env.footnotes[0]!.body)).toContain("Smith, Title.");
	});
});

describe("documents written by real Zotero", () => {
	// What Zotero's Word plugin writes: no ZINC wrapper, a trailing `\* MERGEFORMAT`, `CSL_BIBLIOGRAPHY` after the JSON.
	const zoteroCitation = (cid: string, uri: string) =>
		`ADDIN ZOTERO_ITEM CSL_CITATION ${JSON.stringify({
			citationID: cid,
			properties: { formattedCitation: "(Chen, 2019)", plainCitation: "(Chen, 2019)", noteIndex: 0 },
			citationItems: [{ id: 9, uris: [uri], itemData: { id: 9, type: "article-journal", title: "Machine perfusion" }, locator: "5", label: "page", prefix: "see", "suppress-author": true }],
			schema: "https://github.com/citation-style-language/schema/raw/master/csl-citation.json",
		})} \\* MERGEFORMAT`;
	const zoteroBibl = `ADDIN ZOTERO_BIBL ${JSON.stringify({ uncited: [], omitted: [], custom: [] })} CSL_BIBLIOGRAPHY`;

	test("unwrapped Zotero fields are read (kind, cid, code without MERGEFORMAT) and keep every citation-item key", async () => {
		const { env, call } = setup(["Doc "]);
		env.addExistingField({ story: "main", code: zoteroCitation("zot00001", "http://zotero.org/users/local/abc12345/items/BBBB2222"), text: "(Chen, 2019)", wrapped: false, leadingGapText: "a " });
		env.addExistingField({ story: "main", code: zoteroBibl, text: "Chen, L. (2019)", wrapped: false, leadingGapText: " " });
		const listed = await call("doc.fields", {});
		expect(listed.map((f: any) => [f.kind, cidOf(f) ?? null])).toEqual([["item", "zot00001"], ["bibl", null]]);
		expect(listed[0].code).not.toContain("MERGEFORMAT");
		const parsed = JSON.parse(listed[0].code.slice(listed[0].code.indexOf("{")));
		expect(parsed.citationItems[0]).toMatchObject({ locator: "5", label: "page", prefix: "see", "suppress-author": true });
		expect(parsed.citationItems[0].uris).toEqual(["http://zotero.org/users/local/abc12345/items/BBBB2222"]);
		expect(listed[1].code).toBe(buildBiblCode());
	});

	test("a refresh of a Zotero document rewrites code and text, and the codes stay in Zotero's `ADDIN ZOTERO_ITEM CSL_CITATION {json}` form", async () => {
		const { env, call } = setup(["Doc "]);
		env.addExistingField({ story: "main", code: zoteroCitation("zot00002", "http://zotero.org/users/12345/items/BBBB2222"), text: "(old)", wrapped: false, leadingGapText: "a " });
		env.addExistingField({ story: "main", code: zoteroBibl, text: "old bib", wrapped: false, leadingGapText: " " });
		const listed = await call("doc.fields", { checkTracked: true });
		const newCode = itemCode("zot00002", "BBBB2222", "(Chen, 2019)");
		await call("doc.setMany", {
			items: [
				{ ref: refOf(listed[0]), code: newCode, runs: [{ t: "(Chen, 2019)" }] },
				{ ref: refOf(listed[1]), code: buildBiblCode(), runs: [{ t: "Chen, L. (2019). Machine perfusion." }] },
			],
		});
		const after = await call("doc.fields", {});
		expect(after[0].text).toBe("(Chen, 2019)");
		expect(after[0].code.startsWith("ADDIN ZOTERO_ITEM CSL_CITATION {")).toBe(true);
		expect(after[1].code).toBe("ADDIN ZOTERO_BIBL {\"uncited\":[],\"omitted\":[],\"custom\":[]} CSL_BIBLIOGRAPHY");
		expect(after[1].text).toContain("Machine perfusion");
	});

	test("fields of other add-ins and hand-typed look-alikes are never listed", async () => {
		const { env, call } = setup(["Doc "]);
		env.addExistingField({ story: "main", type: "Addin", code: "ADDIN EN.CITE {}", text: "(EndNote)", wrapped: false, leadingGapText: "a " });
		env.addExistingField({ story: "main", type: "Addin", code: "ADDIN CSL_CITATION {}", text: "(Mendeley)", wrapped: false, leadingGapText: "b " });
		env.addExistingField({ story: "main", code: zoteroCitation("zot00003", "http://zotero.org/users/12345/items/AAAA1111"), text: "(x)", wrapped: false, leadingGapText: "c " });
		expect((await call("doc.fields", {})).map((f: any) => cidOf(f))).toEqual(["zot00003"]);
	});
});
