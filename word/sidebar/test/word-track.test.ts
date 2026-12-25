// End-to-end against a private INVISIBLE Word (see word-e2e.test.ts): Track Changes and the cursor watcher's cost.
// Off by default (it starts WINWORD.EXE). Needs no library copy: it builds a small synthetic library in a temp folder.
// Also holds the cursor-inside-a-citation insert cases (body, footnote, endnote).
//   ZN_WORD_E2E=1 bun test test/word-track.test.ts
// With the user's own Word open, also set ZN_HARNESS_ALLOW_OTHER_WORD=1: the harness then starts a second, private Word
// and lets go of (never quits) any Word it cannot prove it started itself.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { cpSync, existsSync, mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { App, type Pick } from "../src/app";
import { buildItemCode, parseFieldCode } from "../src/fields";
import { HARNESS_EXE, HarnessHost } from "./harness-host";
import { buildTestLibrary } from "./test-library";

const ENABLED = process.env.ZN_WORD_E2E === "1";
const FIX = join(import.meta.dir, "..", "..", "shared", "fixtures", "cite");
const d = ENABLED ? describe : describe.skip;
const key = (i: number) => "ITEM" + String(i).padStart(4, "0");

type FieldInfo = {
	idx: number;
	codeRevisions: number;
	resultRevisions: number;
	codeAllCaps: number;
	resAllCaps: number;
	resSmallCaps: number;
	codeLength: number;
	result: string;
	code: string;
};
type Revision = { type: number; text: string };

d("Track Changes and the cursor watcher in an invisible Word", () => {
	let h: HarnessHost;
	let app: App;
	let tmp: string;
	let citeProc: Bun.Subprocess | null = null;
	const picks: Pick[] = [];

	beforeAll(async () => {
		if (!existsSync(HARNESS_EXE)) throw new Error("build the harness first: pwsh word/build.ps1 -Harness");
		// Zinc's own code builds the test library (zinc-test-library, see test-library.ts)
		tmp = mkdtempSync(join(tmpdir(), "zn-word-track-"));
		const dbPath = join(tmp, "lib.sqlite");
		buildTestLibrary(dbPath, {
			items: Array.from({ length: 12 }, (_, k) => ({
				key: key(k + 1),
				itemType: "journalArticle",
				title: `Liver transplantation outcomes study number ${k + 1}`,
				creators: [{ creatorType: "author", firstName: "Ann", lastName: "Author" + (k + 1) }],
				date: String(1991 + k),
				publicationTitle: "Journal of Hepatology",
			})),
		});
		// Start a private zinc-cite-api backed by this test library so doc.addCitation resolves ITEM0001..ITEM0012.
		const roots = [process.env.CARGO_TARGET_DIR, join(import.meta.dir, "..", "..", "..", "gpui-rs", "target")].filter((x): x is string => !!x);
		const apiExe = roots.flatMap((r) => ["debug", "release"].map((p) => join(r, p, "zinc-cite-api.exe"))).find((p) => existsSync(p));
		if (apiExe) {
			const token = Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("hex");
			citeProc = Bun.spawn([apiExe, "--port", "0", "--db", dbPath], {
				env: { ...process.env, ZN_API_TOKEN: token },
				stdout: "pipe",
				stderr: "inherit",
				stdin: "ignore",
			});
			const rd = (citeProc.stdout as ReadableStream<Uint8Array>).getReader();
			let seen = "", url = "";
			while (!url) {
				const { value, done } = await rd.read();
				if (done) break;
				seen += new TextDecoder().decode(value);
				url = /listening on (http:\/\/\S+)/.exec(seen)?.[1] ?? "";
			}
			rd.releaseLock();
			if (url) {
				process.env.ZN_CITE_API = url;
				process.env.ZN_API_TOKEN = token;
			}
		}
		const cache = join(tmp, "cache");
		mkdirSync(join(cache, "styles"), { recursive: true });
		mkdirSync(join(cache, "locales"), { recursive: true });
		cpSync(join(FIX, "vancouver.csl"), join(cache, "styles", "vancouver.csl"));
		cpSync(join(FIX, "locales-en-US.xml"), join(cache, "locales", "locales-en-US.xml"));
		writeFileSync(join(tmp, "settings.json"), JSON.stringify({ dbPath }));
		h = await HarnessHost.start({ db: dbPath, settings: join(tmp, "settings.json"), cache });
		await h.call("h.start");
		app = new App(h);
		await app.init();
		for (let i = 1; i <= 12; i++) picks.push((await app.pickFromKey(key(i)))!);
	}, 90_000);

	afterAll(async () => {
		await h?.stop();
		if (citeProc) {
			try { citeProc.kill(); } catch { }
			await citeProc.exited.catch(() => { });
		}
	}, 60_000);

	/** A new document "Alpha (1) and beta (2) and gamma (3) end." + bibliography, Track Changes off. */
	async function threeCitations() {
		await h.call("h.newDoc");
		for (const [i, text] of [
			[1, "Alpha claim "],
			[2, " and beta claim "],
			[3, " and gamma claim "],
		] as const) {
			await h.call("h.type", { text });
			await app.insertCitation([picks[i]!]);
		}
		await h.call("h.type", { text: " end." });
		await h.call("h.para");
		await app.insertBibliography();
	}
	const info = () => h.call<FieldInfo[]>("h.fieldInfo");
	const revisions = () => h.call<Revision[]>("h.revisions");
	/** The document variable a refresh sets once it has found every field free of tracked damage (WordDoc.TrackCheckedVar). */
	const trackChecked = async () => (await h.call<{ value: string | null }>("h.docVar", { name: "ZincFieldsTrackChecked" })).value;
	const texts = async () => (await app.readFields()).filter((f) => f.kind === "item").map((f) => f.text);

	test("a refresh with Track Changes on rewrites codes untracked: no JSON in any tracked change, nothing left doubled", async () => {
		await threeCitations();
		await h.call("h.track", { on: true, author: "Reviewer" });
		await h.call("h.cursor", { start: 5 });
		const rep = await app.insertCitation([picks[0]!]); // new first citation: every later number shifts
		expect(rep.updated).toBeGreaterThanOrEqual(4);
		expect(await texts()).toEqual(["(1)", "(2)", "(3)", "(4)"]);
		// the one tracked change is the user's: the inserted citation (as one insertion), never a field code on its own
		const revs = await revisions();
		expect(revs.length).toBe(1);
		expect(revs[0]!.type).toBe(1);
		expect(revs.some((r) => /CSL_CITATION|ZOTERO_BIBL/.test(r.text))).toBe(false);
		for (const f of await info()) {
			expect(f.code.match(/ZOTERO_/g)?.length).toBe(1); // one instruction per code, not old + new
			expect(f.result).not.toContain(")(");
		}
		const fields = await app.readFields({ checkTracked: true });
		expect(fields.every((f) => f.parsed !== null && !f.tracked)).toBe(true);
		expect((await app.refreshAll()).updated).toBe(0); // idempotent
		expect((await h.call<{ on: boolean }>("h.track")).on).toBe(true); // the user's setting is left as it was
		await h.call("h.cursor", { start: 2 });
		await h.call("h.type", { text: "typed later" });
		expect((await revisions()).length).toBe(2); // and the user's own typing (away from the new citation) is still tracked
		await h.call("h.close");
	}, 120_000);

	test("rejecting the tracked citation leaves no stray JSON, and a refresh renumbers again", async () => {
		await threeCitations();
		await h.call("h.track", { on: true, author: "Reviewer" });
		await h.call("h.cursor", { start: 5 });
		await app.insertCitation([picks[0]!]);
		await h.call("h.rejectAll");
		const plain = (await h.call<{ text: string }>("h.text")).text;
		expect(plain).not.toMatch(/CSL_CITATION|citationID/);
		// the renumbering was untracked, so it stays until the next refresh puts it right
		await app.refreshAll();
		expect(await texts()).toEqual(["(1)", "(2)", "(3)"]);
		await h.call("h.close");
	}, 120_000);

	test("a document damaged by an older tracked refresh is read correctly and cleaned by the next refresh", async () => {
		await threeCitations();
		const before = await app.readFields();
		await h.call("h.track", { on: true, author: "Reviewer" });
		// what the add-in used to do: rewrite the code with tracking on (old JSON tracked as deleted, new as inserted)
		const p = parseFieldCode(before[1]!.code)!;
		if (p.kind !== "item") throw new Error("expected a citation");
		// any change to the JSON will do; the schema URL is one a refresh keeps, so only the damage makes it rewrite this field
		const changed = buildItemCode({ ...p.data, schema: String(p.data.schema ?? "") + "#v2" });
		await h.call("h.rawSetCode", { idx: before[1]!.idx, code: changed });
		expect((await info())[1]!.codeRevisions).toBeGreaterThan(0); // old JSON tracked as deleted, new as inserted
		expect((await app.readFields()).every((f) => f.parsed !== null)).toBe(true); // a plain read (popup labels) parses it too
		const damaged = await app.readFields({ checkTracked: true }); // as a refresh reads it
		expect(damaged[1]!.tracked).toBe(true);
		expect(damaged[1]!.parsed).not.toBeNull(); // read as it is with the change accepted
		expect(await trackChecked()).toBeNull(); // damage found: not recorded as checked
		const rep = await app.refreshAll();
		expect(rep.changed.some((c) => c.startsWith(`item#${before[1]!.idx}:`))).toBe(true);
		const after = await info();
		expect(after.every((f) => f.codeRevisions === 0)).toBe(true);
		expect((await app.readFields({ checkTracked: true })).every((f) => !f.tracked && f.parsed !== null)).toBe(true);
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 120_000);

	test("with many tracked changes in the document, a damaged citation is still read and cleaned (only its own changes looked at)", async () => {
		await threeCitations();
		const before = await app.readFields();
		await h.call("h.track", { on: true, author: "Reviewer" });
		const p = parseFieldCode(before[1]!.code)!;
		if (p.kind !== "item") throw new Error("expected a citation");
		await h.call("h.rawSetCode", {
			idx: before[1]!.idx,
			code: buildItemCode({ ...p.data, schema: String(p.data.schema ?? "") + "#v2" }),
		});
		// a document under review: dozens of the user's own tracked changes (separate insertions, in their own
		// paragraph of plain English words so Word's language detector does not stamp a formatting revision on the citations)
		await h.call("h.cursor", { start: 0 });
		await h.call("h.track", { on: false });
		await h.call("h.para");
		for (let i = 0; i < 45; i++) {
			await h.call("h.cursor", { start: 0 });
			await h.call("h.track", { on: true });
			await h.call("h.type", { text: "note" });
			await h.call("h.track", { on: false });
			await h.call("h.type", { text: " " });
		}
		await h.call("h.track", { on: true });
		expect((await revisions()).length).toBeGreaterThan(40);
		const plain = await app.readFields(); // the popup's read: no tracked-change lookups for a code that reads clean
		expect(plain.every((f) => f.parsed !== null)).toBe(true);
		const damaged = await app.readFields({ checkTracked: true });
		expect(damaged.map((f) => f.tracked)).toEqual([false, true, false, false]);
		expect(damaged.every((f) => f.parsed !== null)).toBe(true);
		await app.refreshAll();
		expect((await info()).every((f) => f.codeRevisions === 0)).toBe(true);
		expect((await app.readFields({ checkTracked: true })).every((f) => !f.tracked)).toBe(true);
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 180_000);

	test("a refresh that finds every field clean in a document under review records it, and later refreshes skip the lookups", async () => {
		await threeCitations();
		await app.refreshAll();
		expect(await trackChecked()).toBeNull(); // no tracked changes at all: nothing looked at, the document is left alone
		await h.call("h.track", { on: true, author: "Reviewer" });
		await h.call("h.cursor", { start: 1 });
		await h.call("h.type", { text: "y" }); // the user's own tracked change, away from the fields
		expect((await revisions()).length).toBeGreaterThan(0);
		expect((await app.refreshAll()).updated).toBe(0);
		expect(await trackChecked()).toBe("1");
		expect((await revisions()).length).toBe(1); // the marker is no tracked change of its own
		// later refreshes and edits work as before
		await h.call("h.cursorEnd");
		await app.insertCitation([picks[4]!]);
		const fields = await app.readFields({ checkTracked: true });
		expect(fields.filter((f) => f.kind === "item").length).toBe(4);
		expect(fields.every((f) => f.parsed !== null && !f.tracked)).toBe(true);
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 120_000);

	test("a citation deleted with Track Changes on stays a tracked deletion and leaves the numbering", async () => {
		await threeCitations();
		await h.call("h.track", { on: true, author: "Reviewer" });
		const fields = await app.readFields();
		const second = fields[1]!.parsed!;
		if (second.kind !== "item") throw new Error("expected a citation");
		await app.deleteCitation({ story: "main", idx: fields[1]!.idx }, second.data.citationID);
		const revs = await revisions();
		expect(revs.length).toBe(1);
		expect(revs[0]!.type).toBe(2); // still there as the user's tracked deletion
		expect(await texts()).toEqual(["(1)", "(2)"]); // the deleted one no longer counts: gamma is now (2)
		await h.call("h.close");
	}, 120_000);

	// tracked changes other than insertions and deletions (Word's types 1 and 2): formatting, paragraph properties, style
	const formatting = (revs: Revision[]) => revs.filter((r) => r.type !== 1 && r.type !== 2);

	test("inserting citations and a bibliography with Track Changes on records them as insertions only, no tracked formatting", async () => {
		await h.call("h.newDoc");
		await h.call("h.track", { on: true, author: "Reviewer" });
		await h.call("h.type", { text: "Alpha claim " });
		await app.insertCitation([picks[1]!]);
		await h.call("h.type", { text: " and beta claim " });
		await app.insertCitation([picks[2]!]);
		await h.call("h.type", { text: " end." });
		await h.call("h.para");
		await app.insertBibliography();
		const revs = await revisions();
		expect(revs.length).toBeGreaterThan(0);
		expect(formatting(revs)).toEqual([]); // a formatting change in the bibliography makes Word's tracked-change list loop
		expect((await h.call<{ text: string }>("h.text")).text).toContain("Author2");
		await h.call("h.close");
	}, 120_000);

	test("a refresh rebuilds a bibliography left with tracked formatting, even in a document marked clean, and keeps the user's edits", async () => {
		await threeCitations();
		await h.call("h.track", { on: true, author: "Reviewer" });
		await h.call("h.cursor", { start: 1 });
		await h.call("h.type", { text: "y" }); // the user's own tracked change
		await app.refreshAll();
		expect(await trackChecked()).toBe("1"); // found clean: later scans skip the per-field lookups
		// what older add-ins did: format the bibliography with Track Changes on
		await h.call("h.biblIndentLast");
		expect(formatting(await revisions()).length).toBeGreaterThan(0);
		const fieldsBefore = (await h.call<{ count: number }>("h.fieldCount")).count;
		const textBefore = (await h.call<{ text: string }>("h.text")).text;
		const rep = await app.refreshAll();
		expect(rep.updated).toBe(1); // the bibliography, rebuilt
		const revs = await revisions();
		expect(formatting(revs)).toEqual([]);
		expect(revs.length).toBe(1);
		expect(revs[0]!.type).toBe(1); // the user's "y", still tracked
		expect((await h.call<{ count: number }>("h.fieldCount")).count).toBe(fieldsBefore);
		expect((await h.call<{ text: string }>("h.text")).text.trimEnd()).toBe(textBefore.trimEnd());
		expect(await texts()).toEqual(["(1)", "(2)", "(3)"]);
		expect((await h.call<{ on: boolean }>("h.track")).on).toBe(true);
		expect((await app.refreshAll()).updated).toBe(0); // and now it stays as it is
		await h.call("h.close");
	}, 120_000);

	type BiblStyle = {
		firstLineIndent: number;
		leftIndent: number;
		lineSpacing: number;
		spaceAfter: number;
		tabs: number[];
		paragraphs: { left: number; first: number; style: string }[];
	};
	test("the bibliography is formatted as Zotero does: the Bibliography style holds the format, set once; entries carry only the style", async () => {
		await threeCitations(); // Vancouver: second-field-align flush
		const s = await h.call<BiblStyle>("h.biblStyle");
		// Zotero: indent and tab at 24 + 120 twips per label character, first line hanging by the same, single spacing
		expect(s.leftIndent).toBeGreaterThan(0);
		expect(s.firstLineIndent).toBeCloseTo(-s.leftIndent, 1);
		expect(s.tabs).toEqual([s.leftIndent]);
		const r = (((s.leftIndent * 20 - 24) % 120) + 120) % 120;
		expect(Math.min(r, 120 - r)).toBeLessThan(0.05); // a whole number of label characters
		expect(s.lineSpacing).toBe(12);
		// no direct paragraph formatting: every entry shows the style's indents
		expect(s.paragraphs.length).toBeGreaterThan(1);
		for (const p of s.paragraphs) {
			expect(p.left).toBeCloseTo(s.leftIndent, 1);
			expect(p.first).toBeCloseTo(s.firstLineIndent, 1);
		}
		// the user's own change to the style is kept by later refreshes (bibliographyStyleHasBeenSet)
		await h.call("h.biblStyle", { leftIndent: 50 });
		await h.call("h.cursorEnd");
		await app.insertCitation([picks[5]!]);
		expect((await h.call<BiblStyle>("h.biblStyle")).leftIndent).toBe(50);
		await h.call("h.close");
	}, 120_000);

	test("with Track Changes locked, no citation is changed: inserts and refreshes are refused with the reason", async () => {
		await threeCitations();
		const codes = (await info()).map((f) => f.code);
		const locked = await h.call<{ protection: number; track: boolean }>("h.lockTracking", { on: true });
		expect(locked).toEqual({ protection: 0, track: true });
		expect((await app.docState()).trackingLocked).toBe(true);
		await h.call("h.cursor", { start: 5 });
		await expect(app.insertCitation([picks[0]!])).rejects.toThrow(/Track Changes is locked/);
		await h.call("h.biblIndentLast"); // a tracked change of the user's own, so the bibliography would want a rewrite
		await expect(app.refreshAll()).rejects.toThrow(/Track Changes is locked/);
		// nothing of ours was written: the codes are as they were, and the one tracked change is the user's
		expect((await info()).map((f) => f.code)).toEqual(codes);
		expect((await revisions()).every((r) => !/CSL_CITATION|ZOTERO_/.test(r.text))).toBe(true);
		// unlocked again, Zinc works as before (and cleans the bibliography)
		await h.call("h.lockTracking", { on: false });
		expect((await app.docState()).trackingLocked).toBe(false);
		await app.refreshAll();
		expect(formatting(await revisions())).toEqual([]);
		await h.call("h.close");
	}, 120_000);

	test("the cursor watcher stays out of Word's way while the user types, and reads once the cursor rests", async () => {
		await threeCitations();
		await h.call("h.cursorEnd");
		await h.call("h.watch", { on: true });
		await h.call("h.typeFor", { ms: 2500, every: 100 });
		const typing = await h.call<{ fullReads: number; wordTicks: number }>("h.watch");
		expect(typing.wordTicks).toBeGreaterThan(5);
		expect(typing.fullReads).toBeLessThanOrEqual(1); // never while the selection keeps moving
		await h.call("h.pump", { ms: 1200 });
		const rested = await h.call<{ fullReads: number }>("h.watch");
		expect(rested.fullReads).toBe(typing.fullReads + 1); // one read when it stops, then nothing new to read
		await h.call("h.close");
	}, 120_000);

	// A citation made with the cursor inside another citation goes right after it, in the same story: with the cursor in a
	// note's citation it used to land at the same offset in the body.
	/** "Claim (1) end." in the body, an empty note of the story after it, a citation (picks[1]) in that note; returns the body text. */
	async function citationInNote(story: "fn" | "en") {
		await h.call("h.newDoc");
		await h.call("h.type", { text: "Claim " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.type", { text: " end." });
		await h.call("h.noteAdd", { story });
		await h.call("h.noteSelect", { story, n: 1, at: "end" });
		await app.insertCitation([picks[1]!]);
		const inNote = (await app.readFields()).filter((f) => f.story === story);
		expect(inNote.length).toBe(1);
		return { inNote, body: (await h.call<{ text: string }>("h.text")).text };
	}

	for (const story of ["fn", "en"] as const) {
		test(`a citation made with the cursor inside a citation in an ${story === "fn" ? "foot" : "end"}note goes into that note`, async () => {
			const { inNote, body } = await citationInNote(story);
			const bodyFields = (await app.readFields()).filter((f) => f.story === "main").map((f) => f.text);
			// the cursor inside the note's citation, as a click would put it (the citation is the last thing in the note)
			await h.call("h.noteSelect", { story, n: 1, at: "end" });
			await h.call("h.cursor", { start: inNote[0]!.end - 3 });
			const cur = await h.call<any>("doc.cursor");
			expect(cur.inField).toBe(true);
			expect(cur.ref.story).toBe(story);
			await app.insertCitation([picks[2]!]);
			const fields = await app.readFields();
			const notes = fields.filter((f) => f.story === story);
			expect(notes.length).toBe(2); // both in the note, the old one first
			expect(notes.every((f) => f.note === 1)).toBe(true);
			const cited = notes.map((f) => (f.parsed!.kind === "item" ? f.parsed!.data.citationItems[0]!.uris[0]!.split("/").pop() : null));
			expect(cited).toEqual([key(2), key(3)]);
			expect((await h.call<{ count: number }>(story === "fn" ? "h.footnotes" : "h.endnotes")).count).toBe(1); // no second note
			// the body is as it was: no citation, no text of ours
			expect(fields.filter((f) => f.story === "main").map((f) => f.text)).toEqual(bodyFields);
			expect((await h.call<{ text: string }>("h.text")).text).toBe(body);
			expect((await app.refreshAll()).updated).toBe(0);
			await h.call("h.close");
		}, 120_000);
	}

	test("a citation made with the cursor inside a citation in the body goes right after it, and no note appears", async () => {
		await h.call("h.newDoc");
		await h.call("h.type", { text: "Claim " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.type", { text: " end." });
		const [first] = await app.readFields();
		await h.call("h.cursor", { start: first!.end - 3 });
		expect((await h.call<any>("doc.cursor")).inField).toBe(true);
		await app.insertCitation([picks[1]!]);
		const fields = await app.readFields();
		expect(fields.map((f) => f.story)).toEqual(["main", "main"]);
		expect(fields.map((f) => f.text)).toEqual(["(1)", "(2)"]);
		expect((await h.call<{ text: string }>("h.text")).text).toContain("Claim (1)(2) end.");
		expect((await h.call<{ count: number }>("h.footnotes")).count).toBe(0);
		await h.call("h.close");
	}, 120_000);

	test("a cursor inside a field's hidden code or a selection ending inside a field never nests on either route", async () => {
		await h.call("h.newDoc");
		await h.call("h.type", { text: "Claim " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.type", { text: " end." });
		const [first] = await app.readFields();
		// Put the collapsed cursor strictly inside the hidden field code (first.start is \x13; +10 is inside "ADDIN ZOTERO_ITEM")
		await h.call("h.cursor", { start: first!.start + 10 });
		await app.insertCitation([picks[1]!]);
		let fields = await app.readFields();
		expect((await h.call<{ count: number }>("h.fieldCount")).count).toBe(2);
		expect(fields.map((f) => f.text)).toEqual(["(1)", "(2)"]);
		expect(fields.every((f) => f.parsed !== null)).toBe(true);
		expect((await h.call<{ text: string }>("h.text")).text).toContain("Claim (1)(2) end.");

		// Partial selection starting outside a field and ending inside its hidden code must also land after, never nest
		const second = fields[1]!;
		await h.call("h.cursor", { start: 0, end: second.start + 10 });
		await app.insertCitation([picks[2]!]);
		fields = await app.readFields();
		expect((await h.call<{ count: number }>("h.fieldCount")).count).toBe(3);
		expect(fields.map((f) => f.text)).toEqual(["(1)", "(2)", "(3)"]);
		expect(fields.every((f) => f.parsed !== null)).toBe(true);
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 120_000);

	test("a wrong hasBibliography preference (e.g. after undoing insertBibliography) does no harm in real Word", async () => {
		await h.call("h.newDoc");
		await h.call("h.type", { text: "Alpha " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.para");
		await app.insertBibliography();
		// Undo removes the bibliography field, but Word does not undo CustomDocumentProperties: hasBibliography stays "1"
		await h.call("h.undo", { times: 1 });
		expect((await app.docState()).prefs?.hasBibliography).toBe(true);
		expect((await app.readFields()).some((f) => f.kind === "bibl")).toBe(false);
		await h.call("h.cursor", { start: 2 });
		await app.insertCitation([picks[1]!]);
		expect((await app.docState()).prefs?.hasBibliography).toBe(false);
		expect((await app.readFields()).filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)", "(2)"]);

		// Now insert a bibliography, force hasBibliography="0" in prefs, and verify the next insert still updates it
		await h.call("h.cursorEnd");
		await h.call("h.para");
		await app.insertBibliography();
		const st = await app.docState();
		await h.call("doc.setPrefs", { xml: st.prefsXml!.replace('hasBibliography="1"', 'hasBibliography="0"') });
		expect((await app.docState()).prefs?.hasBibliography).toBe(false);
		await h.call("h.cursor", { start: 2 });
		await app.insertCitation([picks[2]!]);
		expect((await app.docState()).prefs?.hasBibliography).toBe(true);
		const bib = (await app.readFields()).find((f) => f.kind === "bibl");
		expect(bib?.text).toContain("Author3");
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 120_000);

	test("deleting an entry from the reference list asks once, keeps the deletion, and skips asking on a later insert", async () => {
		await h.call("h.newDoc");
		await h.call("h.answer", { keep: true });
		await h.call("h.type", { text: "One " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.type", { text: " two " });
		await app.insertCitation([picks[1]!]);
		await h.call("h.para");
		await app.insertBibliography();
		const bibBefore = (await app.readFields()).find((f) => f.kind === "bibl")!;
		expect(bibBefore.text).toContain("Author2");
		// Delete entry 2 from the bibliography field result in Word
		const cut = bibBefore.text.indexOf("\r");
		expect(cut).toBeGreaterThan(0);
		await h.call("h.cursor", { start: bibBefore.end - 1 - (bibBefore.text.length - cut), end: bibBefore.end - 1 });
		await h.call("h.type", { text: " " });
		expect((await app.readFields()).find((f) => f.kind === "bibl")!.text).not.toContain("Author2");

		const q0 = (await h.call<{ seen: string[] }>("h.questions")).seen.length;
		await h.call("h.cursor", { start: 2 });
		await app.insertCitation([picks[2]!]);
		const q1 = (await h.call<{ seen: string[] }>("h.questions")).seen.slice(q0);
		expect(q1.length).toBe(1);
		expect((await app.readFields()).find((f) => f.kind === "bibl")!.text).not.toContain("Author2");

		// Kept: a second insert does not ask again and leaves the deletion intact
		await h.call("h.cursor", { start: 2 });
		await app.insertCitation([picks[3]!]);
		const q2 = (await h.call<{ seen: string[] }>("h.questions")).seen.slice(q0);
		expect(q2.length).toBe(1);
		expect((await app.readFields()).find((f) => f.kind === "bibl")!.text).not.toContain("Author2");
		await h.call("h.close");
	}, 120_000);

	test("renumbering a tracked-inserted citation by another author preserves its tracked insertion and author", async () => {
		const path = join(tmp, "item8-tracked-ins.docx");
		await h.call("h.newDoc");
		await h.call("h.type", { text: "First " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.type", { text: " second " });
		await h.call("h.track", { on: true });
		await app.insertCitation([picks[1]!]);
		await h.call("h.track", { on: false });
		// Style the suggested citation with a character style, red colour (255), and yellow highlight (7)
		const f2 = (await app.readFields()).filter((f) => f.kind === "item")[1]!;
		await h.call("h.setFont", { start: f2.end - 1 - f2.text.length, end: f2.end - 1, style: "Intense Emphasis", color: 255, highlight: 7 });
		await h.call("h.type", { text: " end." });
		await h.call("h.saveAs", { path });
		await h.call("h.close");

		// Attribute the tracked insertion in document.xml to a different author ("Reviewer") and fixed UTC date
		const ps = [
			"Add-Type -AssemblyName System.IO.Compression.FileSystem;",
			`$z = [System.IO.Compression.ZipFile]::Open('${path.replace(/'/g, "''")}', 'Update');`,
			"try {",
			"  $e = $z.GetEntry('word/document.xml');",
			"  $sr = New-Object System.IO.StreamReader($e.Open()); $xml = $sr.ReadToEnd(); $sr.Dispose();",
			"  $xml = [regex]::Replace($xml, '(<w:ins\\b[^>]*\\bw:author=\")[^\"]*(\")', '${1}Reviewer${2}');",
			"  $xml = [regex]::Replace($xml, '(<w:ins\\b[^>]*\\bw:date=\")[^\"]*(\")', '${1}2026-01-12T10:30:00Z${2}');",
			"  $e.Delete(); $ne = $z.CreateEntry('word/document.xml');",
			"  $sw = New-Object System.IO.StreamWriter($ne.Open()); $sw.Write($xml); $sw.Dispose();",
			"} finally { $z.Dispose() }",
		].join(" ");
		const patchRes = Bun.spawnSync(["pwsh", "-NoProfile", "-Command", ps]);
		expect(patchRes.exitCode).toBe(0);

		await h.call("h.open", { path });
		const parasBefore = (await h.call<{ text: string }>("h.text")).text.split("\r").length;
		await h.call("h.cursor", { start: 2 });
		await app.insertCitation([picks[2]!]);
		expect(await texts()).toEqual(["(1)", "(2)", "(3)"]);
		expect((await h.call<{ text: string }>("h.text")).text.split("\r").length).toBe(parasBefore);
		const xmlAfter = (await h.call<{ xml: string }>("h.docXml")).xml;
		const insBlocks = [...xmlAfter.matchAll(/<w:ins\b[^>]*>[\s\S]*?<\/w:ins>/g)].map((m) => m[0]);
		const delBlocks = [...xmlAfter.matchAll(/<w:del\b[^>]*>[\s\S]*?<\/w:del>/g)].map((m) => m[0]);
		expect(delBlocks.length).toBe(0);
		expect(insBlocks.length).toBe(1);
		expect(insBlocks[0]).toContain('w:author="Reviewer"');
		expect(insBlocks[0]).toContain('w:date="2026-01-12T10:30:00Z"');
		expect(insBlocks[0]).toContain("(3)");
		// Direct colour, highlight and character style survive the InsertXML rewrite
		const f3 = (await app.readFields()).filter((f) => f.kind === "item")[2]!;
		const fmtAfter = await h.call<{ color: number; highlight: number; style: string }>("h.fontOf", {
			start: f3.end - 1 - f3.text.length,
			end: f3.end - 1,
		});
		expect(fmtAfter.color).toBe(255);
		expect(fmtAfter.highlight).toBe(7);
		expect(fmtAfter.style).toBe("Intense Emphasis");
		// One undo restores Reviewer's citation back to "(2)"
		expect((await h.call<{ ok: boolean }>("h.undo", { times: 1 })).ok).toBe(true);
		expect(await texts()).toEqual(["(1)", "(2)"]);
		const xmlUndo = (await h.call<{ xml: string }>("h.docXml")).xml;
		expect(
			[...xmlUndo.matchAll(/<w:ins\b[^>]*>[\s\S]*?<\/w:ins>/g)].some((m) => /w:author="Reviewer"/.test(m[0]) && m[0].includes("(2)")),
		).toBe(true);
		await h.call("h.close");
	}, 120_000);

	test("a tracked formatting change across a citation (code and result) is not flagged as tracked damage and survives refresh", async () => {
		await h.call("h.newDoc");
		await h.call("h.type", { text: "Alpha " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.type", { text: " beta " });
		await app.insertCitation([picks[1]!]);
		await h.call("h.type", { text: " end." });
		const f1 = (await app.readFields())[0]!;
		await h.call("h.track", { on: true, author: "Reviewer" });
		await h.call("h.setFont", { start: f1.start, end: f1.end, bold: 1 });
		const beforeInfo = await info();
		expect(beforeInfo[0]!.codeRevisions).toBeGreaterThan(0);
		expect(beforeInfo[0]!.resultRevisions).toBeGreaterThan(0);
		expect((await revisions()).some((r) => r.type === 3)).toBe(true);

		const checked = await app.readFields({ checkTracked: true });
		expect(checked.every((f) => !f.tracked)).toBe(true);
		expect((await app.refreshAll()).updated).toBe(0);
		expect((await revisions()).some((r) => r.type === 3)).toBe(true);
		expect((await info())[0]!.resultRevisions).toBeGreaterThan(0);
		await h.call("h.close");
	}, 120_000);

	test("renumbering a tracked-inserted citation by Reviewer that also carries a tracked formatting change keeps its insertion, author and date", async () => {
		const path = join(tmp, "tracked-insert-with-fmt.docx");
		await h.call("h.newDoc");
		await h.call("h.type", { text: "Alpha " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.type", { text: " beta " });
		await h.call("h.track", { on: true });
		await app.insertCitation([picks[1]!]);
		await h.call("h.track", { on: false });
		await h.call("h.saveAs", { path });
		await h.call("h.close");

		const ps = [
			"Add-Type -AssemblyName System.IO.Compression.FileSystem;",
			`$z = [System.IO.Compression.ZipFile]::Open('${path.replace(/'/g, "''")}', 'Update');`,
			"try {",
			"  $e = $z.GetEntry('word/document.xml');",
			"  $sr = New-Object System.IO.StreamReader($e.Open()); $xml = $sr.ReadToEnd(); $sr.Dispose();",
			"  $xml = [regex]::Replace($xml, '(<w:ins\\b[^>]*\\bw:author=\")[^\"]*(\")', '${1}Reviewer${2}');",
			"  $xml = [regex]::Replace($xml, '(<w:ins\\b[^>]*\\bw:date=\")[^\"]*(\")', '${1}2026-01-12T10:30:00Z${2}');",
			"  $e.Delete(); $ne = $z.CreateEntry('word/document.xml');",
			"  $sw = New-Object System.IO.StreamWriter($ne.Open()); $sw.Write($xml); $sw.Dispose();",
			"} finally { $z.Dispose() }",
		].join("\n");
		const patch30 = Bun.spawnSync(["pwsh", "-NoProfile", "-Command", ps]);
		if (patch30.exitCode !== 0) throw new Error(new TextDecoder().decode(patch30.stderr));
		expect(patch30.exitCode).toBe(0);

		await h.call("h.open", { path });
		const f2 = (await app.readFields())[1]!;
		// A second author stamps a tracked formatting revision onto Reviewer's suggested citation (Revisions.Count >= 2).
		await h.call("h.track", { on: true, author: "Editor" });
		await h.call("h.setFont", { start: f2.start, end: f2.end, bold: 1 });
		await h.call("h.track", { on: false });
		expect((await info())[1]!.resultRevisions).toBeGreaterThanOrEqual(2);

		await h.call("h.cursor", { start: 2 });
		await app.insertCitation([picks[2]!]);
		expect(await texts()).toEqual(["(1)", "(2)", "(3)"]);
		const xmlAfter = (await h.call<{ xml: string }>("h.docXml")).xml;
		const insBlocks = [...xmlAfter.matchAll(/<w:ins\b[^>]*>[\s\S]*?<\/w:ins>/g)].map((m) => m[0]);
		const delBlocks = [...xmlAfter.matchAll(/<w:del\b[^>]*>[\s\S]*?<\/w:del>/g)].map((m) => m[0]);
		expect(delBlocks.length).toBe(0);
		expect(insBlocks.length).toBe(1);
		expect(insBlocks[0]).toContain('w:author="Reviewer"');
		expect(insBlocks[0]).toContain('w:date="2026-01-12T10:30:00Z"');
		expect(insBlocks[0]).toContain("(3)");
		await h.call("h.close");
	}, 120_000);

	test("30 citations with tracking on, two reviewers, deleted citation, suggested citation and deleted sentence: fast, equal to old route, one undo", async () => {
		const basePath = join(tmp, "tracked-30-base.docx");
		await h.call("h.newDoc");
		for (let i = 0; i < 30; i++) {
			await h.call("h.type", { text: `Para ${i + 1} claim ` });
			await app.insertCitation([picks[i % picks.length]!]);
			await h.call("h.type", { text: " end." });
			await h.call("h.para");
		}
		await app.insertBibliography();
		await h.call("h.saveAs", { path: basePath });
		await h.call("h.close");

		// Patch two reviewers' tracked changes directly into word/document.xml:
		// Alice deletes citation #10 as a whole and deletes a sentence in Para 3;
		// Bob suggests citation #20 as a whole and inserts a tracked note in Para 15.
		const ps = [
			"Add-Type -AssemblyName System.IO.Compression.FileSystem;",
			`$z = [System.IO.Compression.ZipFile]::Open('${basePath.replace(/'/g, "''")}', 'Update');`,
			"try {",
			"  $e = $z.GetEntry('word/document.xml');",
			"  $sr = New-Object System.IO.StreamReader($e.Open()); $xml = $sr.ReadToEnd(); $sr.Dispose();",
			"  $runRe = [regex]'<w:r\\b[^>]*>(?:(?!</w:r>)[\\s\\S])*?</w:r>';",
			"  $matches = $runRe.Matches($xml);",
			"  $fields = New-Object System.Collections.Generic.List[object];",
			"  $depth = 0; $open = -1; $code = ''; $inRes = $false;",
			"  foreach ($m in $matches) {",
			"    $b = $m.Value;",
			"    if ($b -match 'w:fldCharType=\"begin\"') { if ($depth -eq 0) { $open = $m.Index; $code = ''; $inRes = $false }; $depth++ }",
			"    elseif ($b -match 'w:fldCharType=\"separate\"') { if ($depth -eq 1) { $inRes = $true } }",
			"    elseif ($b -match 'w:fldCharType=\"end\"') { $depth--; if ($depth -eq 0 -and $open -ge 0) { if ($code -match 'ZOTERO_ITEM') { $fields.Add(@{s=$open; e=($m.Index + $m.Length)}) }; $open = -1 } }",
			"    elseif ($depth -eq 1 -and -not $inRes) { foreach ($im in [regex]::Matches($b, '<w:instrText[^>]*>([\\s\\S]*?)</w:instrText>')) { $code += $im.Groups[1].Value } }",
			"  }",
			"  if ($fields.Count -ne 30) { throw ('expected 30 item fields, got ' + $fields.Count) }",
			"  # Wrap field #20 (index 19) as Bob's tracked insertion first (higher offset)",
			"  $f20 = $fields[19]; $seg20 = $xml.Substring($f20.s, $f20.e - $f20.s);",
			"  $ins20 = '<w:ins w:id=\"920\" w:author=\"Bob\" w:date=\"2026-01-12T10:30:00Z\">' + $seg20 + '</w:ins>';",
			"  $xml = $xml.Substring(0, $f20.s) + $ins20 + $xml.Substring($f20.e);",
			"  # Wrap field #10 (index 9) as Alice's tracked deletion",
			"  $f10 = $fields[9]; $seg10 = $xml.Substring($f10.s, $f10.e - $f10.s);",
			"  $seg10 = $seg10 -replace '<w:instrText\\b','<w:delInstrText' -replace '</w:instrText>','</w:delInstrText>' -replace '<w:t\\b','<w:delText' -replace '</w:t>','</w:delText>';",
			"  $del10 = '<w:del w:id=\"910\" w:author=\"Alice\" w:date=\"2026-01-11T09:00:00Z\">' + $seg10 + '</w:del>';",
			"  $xml = $xml.Substring(0, $f10.s) + $del10 + $xml.Substring($f10.e);",
			"  # Alice's deleted sentence and Bob's inserted note (inserted before the paragraph's run, outside <w:r>)",
			"  $xml = ([regex]'(<w:r\\b[^>]*>(?:(?!</w:r>)[\\s\\S])*?Para 3 claim (?:(?!</w:r>)[\\s\\S])*?</w:r>)').Replace($xml, '<w:del w:id=\"911\" w:author=\"Alice\" w:date=\"2026-01-11T09:05:00Z\"><w:r><w:delText xml:space=\"preserve\">Deleted sentence. </w:delText></w:r></w:del>$1', 1);",
			"  $xml = ([regex]'(<w:r\\b[^>]*>(?:(?!</w:r>)[\\s\\S])*?Para 15 claim (?:(?!</w:r>)[\\s\\S])*?</w:r>)').Replace($xml, '<w:ins w:id=\"921\" w:author=\"Bob\" w:date=\"2026-01-12T10:35:00Z\"><w:r><w:t xml:space=\"preserve\">Bob note. </w:t></w:r></w:ins>$1', 1);",
			"  $e.Delete(); $ne = $z.CreateEntry('word/document.xml');",
			"  $sw = New-Object System.IO.StreamWriter($ne.Open(), (New-Object Text.UTF8Encoding($false))); $sw.Write($xml); $sw.Dispose();",
			"} finally { $z.Dispose() }",
		].join("\n");
		const patch30 = Bun.spawnSync(["pwsh", "-NoProfile", "-Command", ps]);
		if (patch30.exitCode !== 0) throw new Error(new TextDecoder().decode(patch30.stderr));
		expect(patch30.exitCode).toBe(0);

		const copy1 = join(tmp, "tracked-30-fast.docx");
		const copy2 = join(tmp, "tracked-30-old.docx");
		const copy3 = join(tmp, "tracked-30-undo.docx");
		cpSync(basePath, copy1);
		cpSync(basePath, copy2);
		cpSync(basePath, copy3);

		// 1. Fast route with tracking ON
		await h.call("h.open", { path: copy1 });
		await h.call("h.track", { on: true });
		const { pos: pos1 } = await h.call<{ pos: number }>("doc.locate", { afterText: "Para 5 claim " });
		await h.call("h.cursor", { start: pos1 });
		let addRes: { ok?: boolean; reason?: string } | undefined;
		const fastHost = {
			call: async <T = any>(m: string, p?: Record<string, unknown>): Promise<T> => {
				const r = await h.call<T>(m, p);
				if (m === "doc.addCitation") addRes = r as { ok?: boolean; reason?: string };
				return r;
			},
			on: h.on.bind(h),
		};
		const fastApp = new App(fastHost);
		await fastApp.init();
		await fastApp.insertCitation([picks[11]!]);
		expect(addRes).toMatchObject({ ok: true });
		const fastFields = await app.readFields({ checkTracked: true });
		const fastTexts = fastFields.map((f) => `${f.kind}:${f.text}`);
		const fastXml = (await h.call<{ xml: string }>("h.docXml")).xml;
		expect(fastFields.filter((f) => f.kind === "item").length).toBe(30); // 30 - 1 deleted + 1 inserted = 30
		expect((await app.refreshAll()).updated).toBe(0);
		// Bob's suggested citation kept its author & date and was renumbered cleanly; Alice's deleted citation & sentence stayed.
		const bobIns = [...fastXml.matchAll(/<w:ins\b[^>]*w:author="Bob"[^>]*>[\s\S]*?<\/w:ins>/g)].map((m) => m[0]);
		expect(bobIns.some((b) => b.includes('w:date="2026-01-12T10:30:00Z"') && b.includes("ZOTERO_ITEM"))).toBe(true);
		expect(fastXml).toContain("Deleted sentence.");
		expect((await revisions()).every((r) => !/CSL_CITATION|ZOTERO_ITEM|ZOTERO_BIBL|citationID/.test(r.text))).toBe(true);
		await h.call("h.close");

		// 2. Old route on identical copy: texts and field count must match
		await h.call("h.open", { path: copy2 });
		await h.call("h.track", { on: true });
		const { pos: pos2 } = await h.call<{ pos: number }>("doc.locate", { afterText: "Para 5 claim " });
		await h.call("h.cursor", { start: pos2 });
		const oldHost = {
			call: async <T = any>(m: string, p?: Record<string, unknown>): Promise<T> => {
				if (m === "doc.addCitation" || m === "doc.prepare" || m === "doc.cancelPrepare") throw new Error("unknown method: " + m);
				return h.call<T>(m, p);
			},
			on: h.on.bind(h),
		};
		const oldApp = new App(oldHost);
		await oldApp.init();
		await oldApp.insertCitation([picks[11]!]);
		const oldFields = await app.readFields({ checkTracked: true });
		expect(fastTexts).toEqual(oldFields.map((f) => `${f.kind}:${f.text}`));
		await h.call("h.close");

		// 3. Single undo restores exact pre-insert state
		await h.call("h.open", { path: copy3 });
		await h.call("h.track", { on: true });
		const { pos: pos3 } = await h.call<{ pos: number }>("doc.locate", { afterText: "Para 5 claim " });
		await h.call("h.cursor", { start: pos3 });
		const beforeUndoFields = (await app.readFields({ checkTracked: true })).map((f) => `${f.kind}:${f.text}`);
		const beforeUndoRevs = await revisions();
		const undoApp = new App(h);
		await undoApp.init();
		await undoApp.insertCitation([picks[11]!]);
		expect((await h.call<{ ok: boolean }>("h.undo", { times: 1 })).ok).toBe(true);
		expect((await app.readFields({ checkTracked: true })).map((f) => `${f.kind}:${f.text}`)).toEqual(beforeUndoFields);
		expect(await revisions()).toEqual(beforeUndoRevs);
		await h.call("h.close");
	}, 240_000);

	test("deleted citation in a footnote and deleted citation in body before cursor: fast, equal to old route, one undo", async () => {
		const basePath = join(tmp, "tracked-fn-body-del.docx");
		await h.call("h.newDoc");
		await h.call("h.type", { text: "Alpha " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.type", { text: " beta " });
		await app.insertCitation([picks[1]!]);
		await h.call("h.type", { text: " noteAnchor" });
		await h.call("h.noteAdd", { story: "fn" });
		await h.call("h.noteSelect", { story: "fn", n: 1, at: "end" });
		await h.call("h.type", { text: "FnA " });
		await app.insertCitation([picks[2]!]);
		await h.call("h.noteSelect", { story: "fn", n: 1, at: "end" });
		await h.call("h.type", { text: " FnB " });
		await app.insertCitation([picks[3]!]);
		await h.call("h.cursorEnd");
		await h.call("h.type", { text: " gamma " });
		await app.insertCitation([picks[4]!]);
		await h.call("h.para");
		await app.insertBibliography();

		// Delete body citation #2 and footnote citation #1 with Track Changes on.
		const init = await app.readFields();
		const bodyDel = init.filter((f) => f.story === "main" && f.kind === "item")[1]!;
		const fnDel = init.filter((f) => f.story === "fn" && f.kind === "item")[0]!;
		await h.call("h.track", { on: true, author: "Reviewer" });
		await h.call("doc.delete", { ref: { story: "main", idx: bodyDel.idx, kind: "item" } });
		await h.call("doc.delete", { ref: { story: "fn", idx: fnDel.idx, kind: "item" } });
		await h.call("h.track", { on: false });
		await h.call("h.saveAs", { path: basePath });
		await h.call("h.close");

		const cFast = join(tmp, "tracked-fn-body-fast.docx");
		const cOld = join(tmp, "tracked-fn-body-old.docx");
		const cUndo = join(tmp, "tracked-fn-body-undo.docx");
		cpSync(basePath, cFast);
		cpSync(basePath, cOld);
		cpSync(basePath, cUndo);

		// 1. Fast route (cursor after the deleted body citation)
		await h.call("h.open", { path: cFast });
		await h.call("h.track", { on: true });
		const { pos: pos1 } = await h.call<{ pos: number }>("doc.locate", { afterText: " gamma " });
		await h.call("h.cursor", { start: pos1 });
		let addRes: { ok?: boolean; reason?: string } | undefined;
		const fastHost = {
			call: async <T = any>(m: string, p?: Record<string, unknown>): Promise<T> => {
				const r = await h.call<T>(m, p);
				if (m === "doc.addCitation") addRes = r as { ok?: boolean; reason?: string };
				return r;
			},
			on: h.on.bind(h),
		};
		const fastApp = new App(fastHost);
		await fastApp.init();
		await fastApp.insertCitation([picks[5]!]);
		expect(addRes).toMatchObject({ ok: true });
		const fastFields = (await app.readFields({ checkTracked: true })).map((f) => `${f.story}:${f.kind}:${f.text}`);
		expect((await app.refreshAll()).updated).toBe(0);
		await h.call("h.close");

		// 2. Old route parity
		await h.call("h.open", { path: cOld });
		await h.call("h.track", { on: true });
		const { pos: pos2 } = await h.call<{ pos: number }>("doc.locate", { afterText: " gamma " });
		await h.call("h.cursor", { start: pos2 });
		const oldHost = {
			call: async <T = any>(m: string, p?: Record<string, unknown>): Promise<T> => {
				if (m === "doc.addCitation" || m === "doc.prepare" || m === "doc.cancelPrepare") throw new Error("unknown method: " + m);
				return h.call<T>(m, p);
			},
			on: h.on.bind(h),
		};
		const oldApp = new App(oldHost);
		await oldApp.init();
		await oldApp.insertCitation([picks[5]!]);
		const oldFields = (await app.readFields({ checkTracked: true })).map((f) => `${f.story}:${f.kind}:${f.text}`);
		expect(fastFields).toEqual(oldFields);
		await h.call("h.close");

		// 3. One undo restores exact state
		await h.call("h.open", { path: cUndo });
		await h.call("h.track", { on: true });
		const { pos: pos3 } = await h.call<{ pos: number }>("doc.locate", { afterText: " gamma " });
		await h.call("h.cursor", { start: pos3 });
		const beforeUndo = (await app.readFields({ checkTracked: true })).map((f) => `${f.story}:${f.kind}:${f.text}`);
		const undoApp = new App(h);
		await undoApp.init();
		await undoApp.insertCitation([picks[5]!]);
		expect((await h.call<{ ok: boolean }>("h.undo", { times: 1 })).ok).toBe(true);
		expect((await app.readFields({ checkTracked: true })).map((f) => `${f.story}:${f.kind}:${f.text}`)).toEqual(beforeUndo);
		await h.call("h.close");
	}, 180_000);

	test("revisions view (Markup 0, 1, 2 and ShowRevisions) is preserved after fast insert and after mid-command Stop", async () => {
		await threeCitations();
		await h.call("h.track", { on: true, author: "Reviewer" });
		for (const markup of [0, 1, 2] as const) {
			const before = await h.call<{ show: boolean; view: number; markup: number }>("h.revView", { view: 0, markup });
			expect(before.markup).toBe(markup);
			await h.call("h.cursor", { start: 5 });
			let addRes: { ok?: boolean } | undefined;
			const fastHost = {
				call: async <T = any>(m: string, p?: Record<string, unknown>): Promise<T> => {
					const r = await h.call<T>(m, p);
					if (m === "doc.addCitation") addRes = r as { ok?: boolean };
					return r;
				},
				on: h.on.bind(h),
			};
			const fastApp = new App(fastHost);
			await fastApp.init();
			await fastApp.insertCitation([picks[4 + markup]!]);
			expect(addRes).toMatchObject({ ok: true });
			expect(await h.call("h.revView")).toEqual(before);

			// Mid-command Stop (h.meanwhile edits a citation that WriteBatch will renumber so WriteBatch aborts):
			// view must still be restored (inserting at start:5 shifts existing citations by +1).
			const fLast = (await app.readFields()).filter((f) => f.kind === "item").at(-1)!;
			await h.call("h.cursor", { start: 5 });
			await h.call("h.meanwhile", {
				actions: [{ method: "h.rawSetCode", params: { idx: fLast.idx + 1, code: 'ADDIN ZOTERO_ITEM CSL_CITATION {"changed":true}' } }],
			});
			const stopRes = await h.call<{ ok?: boolean; reason?: string }>("doc.addCitation", {
				name: "Insert citation",
				citation: { items: [{ key: key(8) }] },
			});
			expect(stopRes?.ok).toBe(false);
			expect(await h.call("h.revView")).toEqual(before);
		}
		await h.call("h.close");
	}, 180_000);

	test("one undo after inserting in the body restores renumbered footnote and endnote citations too", async () => {
		const path = join(tmp, "item9-fn-en-undo.docx");
		await h.call("h.newDoc");
		await h.call("h.type", { text: "Body " });
		await app.insertCitation([picks[0]!]);
		await h.call("h.type", { text: " mid " });
		await h.call("h.noteAdd", { story: "fn" });
		await h.call("h.noteSelect", { story: "fn", n: 1, at: "end" });
		await app.insertCitation([picks[1]!]);
		await h.call("h.cursorEnd");
		await h.call("h.noteAdd", { story: "en" });
		await h.call("h.noteSelect", { story: "en", n: 1, at: "end" });
		await app.insertCitation([picks[2]!]);
		await h.call("h.cursorEnd");
		await h.call("h.para");
		await app.insertBibliography();
		await h.call("h.saveAs", { path });
		await h.call("h.close");

		await h.call("h.open", { path });
		const { pos } = await h.call<{ pos: number }>("doc.locate", { afterText: "mid " });
		await h.call("h.cursor", { start: pos });
		await app.insertCitation([picks[3]!]);
		const after = await app.readFields();
		expect(after.find((f) => f.story === "fn")?.text).toBe("(3)");
		expect(after.find((f) => f.story === "en")?.text).toBe("(4)");

		expect((await h.call<{ ok: boolean }>("h.undo", { times: 1 })).ok).toBe(true);
		const undone = await app.readFields();
		expect(undone.filter((f) => f.kind === "item").map((f) => `${f.story}:${f.text}`)).toEqual(["main:(1)", "fn:(2)", "en:(3)"]);
		await h.call("h.close");
	}, 120_000);

	test("citations in All Caps (direct or style) and Small Caps keep valid JSON and visible formatting", async () => {
		const adds: Array<{ ok?: boolean; reason?: string }> = [];
		const spyHost = {
			call: async <T = any>(m: string, p?: Record<string, unknown>): Promise<T> => {
				const r = await h.call<T>(m, p);
				if (m === "doc.addCitation") adds.push(r as { ok?: boolean; reason?: string });
				return r;
			},
			on: h.on.bind(h),
		};
		const spyApp = new App(spyHost);
		await spyApp.init();

		await h.call("h.newDoc");
		// 1. Normal paragraph (establishes document preferences so subsequent inserts can use the fast route)
		await h.call("h.type", { text: "Normal " });
		await spyApp.insertCitation([picks[0]!]);
		await h.call("h.para");

		// 2. Direct All Caps paragraph: insert inside All Caps text (fast route)
		const p2Start = (await h.call<{ pos: number }>("doc.locate", { end: true })).pos;
		await h.call("h.type", { text: "Direct caps " });
		const p2End = (await h.call<{ pos: number }>("doc.locate", { end: true })).pos;
		await h.call("h.setFont", { start: p2Start, end: p2End, allCaps: -1 });
		await h.call("h.cursorEnd");
		await spyApp.insertCitation([picks[1]!]);
		expect(adds.at(-1)).toMatchObject({ ok: true });
		await h.call("h.para");

		// 3. Paragraph whose style has All Caps: insert inside style All Caps (fast route)
		const p3Start = (await h.call<{ pos: number }>("doc.locate", { end: true })).pos;
		await h.call("h.type", { text: "Style caps " });
		const p3End = (await h.call<{ pos: number }>("doc.locate", { end: true })).pos;
		await h.call("h.setFont", { start: p3Start, end: p3End, newAllCapsStyle: "AllCapsHeading" });
		await h.call("h.cursorEnd");
		await spyApp.insertCitation([picks[2]!]);
		expect(adds.at(-1)).toMatchObject({ ok: true });
		await h.call("h.para");

		// 4. Small Caps paragraph: insert inside Small Caps (fast route)
		const p4Start = (await h.call<{ pos: number }>("doc.locate", { end: true })).pos;
		await h.call("h.type", { text: "Small caps " });
		const p4End = (await h.call<{ pos: number }>("doc.locate", { end: true })).pos;
		await h.call("h.setFont", { start: p4Start, end: p4End, style: "Normal", smallCaps: -1 });
		await h.call("h.cursorEnd");
		await spyApp.insertCitation([picks[3]!]);
		expect(adds.at(-1)).toMatchObject({ ok: true });

		// Verify all 4 citations parse cleanly and keep their visible formatting
		const info1 = await h.call<FieldInfo[]>("h.fieldInfo");
		expect(info1.map((f) => f.result)).toEqual(["(1)", "(2)", "(3)", "(4)"]);
		expect(info1[1]!.codeAllCaps).toBe(0);
		expect(info1[1]!.resAllCaps).toBe(-1);
		expect(info1[2]!.codeAllCaps).toBe(0);
		expect(info1[2]!.resAllCaps).toBe(-1);
		// Small Caps never uppercases the field code, even if applied directly across the whole field
		const fields1 = await spyApp.readFields();
		await h.call("h.setFont", { start: fields1[3]!.start, end: fields1[3]!.end, smallCaps: -1 });
		expect(fields1.filter((f) => f.kind === "item").map((f) => parseFieldCode(f.code)?.kind)).toEqual(["item", "item", "item", "item"]);
		expect((await spyApp.refreshAll()).updated).toBe(0);

		// 5. Simulate an existing document whose citation (field 1) had All Caps applied AFTER insertion, with Track Changes ON
		const f1 = fields1[0]!;
		await h.call("h.setFont", { start: f1.start, end: f1.end, allCaps: -1 });
		const broken = (await h.call<FieldInfo[]>("h.fieldInfo"))[0]!;
		expect(broken.code).toBe(broken.code.toUpperCase());

		await h.call("h.track", { on: true });
		await h.call("h.cursorEnd");
		await h.call("h.type", { text: " " });
		// Adding next to the All-Caps code repairs in place inside the undo record on the fast route without creating tracked formatting revisions
		await spyApp.insertCitation([picks[4]!]);
		expect(adds.at(-1)).toMatchObject({ ok: true });

		const infoAfterRepair = await h.call<FieldInfo[]>("h.fieldInfo");
		expect(infoAfterRepair.map((f) => f.result)).toEqual(["(1)", "(2)", "(3)", "(4)", "(5)"]);
		// Field 1's hidden code is repaired (AllCaps off) while its visible citation stays All Caps
		expect(infoAfterRepair[0]!.codeAllCaps).toBe(0);
		expect(infoAfterRepair[0]!.resAllCaps).toBe(-1);
		// No tracked formatting revisions created on the repaired citation or anywhere in the document
		const revs = await h.call<Revision[]>("h.revisions");
		expect(revs.filter((r) => r.type !== 1)).toEqual([]);

		// Refresh sees everything clean, edit works on an All Caps citation, and a later insert runs on the fast route with 1-undo
		expect((await spyApp.refreshAll()).updated).toBe(0);
		const fieldsNow = await spyApp.readFields();
		const parsed3 = parseFieldCode(fieldsNow[2]!.code);
		expect(parsed3?.kind).toBe("item");
		await spyApp.updateCitation(fieldsNow[2]!, parsed3!.kind === "item" ? parsed3!.data.citationID : "", [picks[2]!, picks[5]!]);
		const infoAfterEdit = await h.call<FieldInfo[]>("h.fieldInfo");
		expect(infoAfterEdit[2]!.result).toBe("(3,4)");
		expect(infoAfterEdit[2]!.codeAllCaps).toBe(0);
		expect(infoAfterEdit[2]!.resAllCaps).toBe(-1);

		await h.call("h.cursorEnd");
		await h.call("h.type", { text: " " });
		await spyApp.insertCitation([picks[6]!]);
		expect(adds.at(-1)).toMatchObject({ ok: true });
		expect((await spyApp.readFields()).filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)", "(2)", "(3,4)", "(5)", "(6)", "(7)"]);
		expect((await h.call<{ ok: boolean }>("h.undo", { times: 1 })).ok).toBe(true);
		expect((await spyApp.readFields()).filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)", "(2)", "(3,4)", "(5)", "(6)"]);
		await h.call("h.close");
	}, 180_000);

	test("a refresh keeps updating an author-date citation in All Caps text", async () => {
		await h.call("h.newDoc");
		await h.call("h.type", { text: "Heading " });
		await app.setStyle("apa", "en-US");
		const end = (await h.call<{ pos: number }>("doc.locate", { end: true })).pos;
		await h.call("h.setFont", { start: 0, end, allCaps: -1 });
		await h.call("h.cursorEnd");
		await app.insertCitation([picks[0]!]);
		const [cited] = await app.readFields();
		// Word returns the visible text in capitals: not a hand edit, and nothing to write
		expect(cited!.text).toBe(cited!.text.toUpperCase());
		expect(cited!.text).toMatch(/[A-Z]/);
		expect(await app.refreshAll({ onModified: () => "keep" })).toMatchObject({ updated: 0, kept: 0 });
		await app.setStyle("vancouver", "en-US");
		expect((await h.call<FieldInfo[]>("h.fieldInfo")).map((f) => f.result)).toEqual(["(1)"]);
	});

	test("reading an old All Caps citation never dirties doc.Saved or alters Undo/Redo, and adding next to it stays fast", async () => {
		const adds: Array<{ ok?: boolean; reason?: string }> = [];
		const spyHost = {
			call: async <T = any>(m: string, p?: Record<string, unknown>): Promise<T> => {
				const r = await h.call<T>(m, p);
				if (m === "doc.addCitation") adds.push(r as { ok?: boolean; reason?: string });
				return r;
			},
			on: h.on.bind(h),
		};
		const spyApp = new App(spyHost);
		await spyApp.init();

		const path = join(tmp, "old-allcaps-readonly.docx");
		await h.call("h.newDoc");
		await h.call("h.type", { text: "Heading " });
		await spyApp.insertCitation([picks[0]!]);
		const initial = await spyApp.readFields();
		const f1 = initial[0]!;
		// Simulate an old document where the entire citation (code + result) has All Caps
		await h.call("h.setFont", { start: f1.start, end: f1.end, allCaps: -1 });
		await h.call("h.saveAs", { path });
		await h.call("h.close");

		await h.call("h.open", { path });
		expect((await h.call<{ saved: boolean }>("h.saved")).saved).toBe(true);
		const rawBefore = (await h.call<FieldInfo[]>("h.fieldInfo"))[0]!;
		expect(rawBefore.code).toBe(rawBefore.code.toUpperCase());

		// Reading via doc.cursor (several times) and doc.fields (with & without checkTracked) must return mixed-case JSON without dirtying doc.Saved
		const insidePos = f1.end - 2;
		await h.call("h.cursor", { start: insidePos });
		for (let k = 0; k < 3; k++) {
			const cur = await h.call<{ code?: string; kind?: string }>("doc.cursor");
			expect(cur.kind).toBe("item");
			expect(parseFieldCode(cur.code ?? "")?.kind).toBe("item");
		}
		for (const checkTracked of [false, true]) {
			const flds = await h.call<{ kind: string; code: string }[]>("doc.fields", { checkTracked });
			expect(flds.length).toBe(1);
			expect(parseFieldCode(flds[0]!.code)?.kind).toBe("item");
		}
		expect((await h.call<{ saved: boolean }>("h.saved")).saved).toBe(true);

		// Undo/Redo stack must be untouched by reads: type one word, read, one Undo removes the word, Redo brings it back
		await h.call("h.cursorEnd");
		await h.call("h.type", { text: " sentinel" });
		expect((await h.call<{ text: string }>("h.text")).text.toLowerCase()).toContain("sentinel");
		await h.call("h.cursor", { start: insidePos });
		const curAfterType = await h.call<{ code?: string }>("doc.cursor");
		expect(parseFieldCode(curAfterType.code ?? "")?.kind).toBe("item");
		await h.call("doc.fields", { checkTracked: false });
		await h.call("doc.fields", { checkTracked: true });

		expect((await h.call<{ ok: boolean }>("h.undo", { times: 1 })).ok).toBe(true);
		expect((await h.call<{ text: string }>("h.text")).text.toLowerCase()).not.toContain("sentinel");
		expect((await h.call<{ ok: boolean }>("h.redo", { times: 1 })).ok).toBe(true);
		expect((await h.call<{ text: string }>("h.text")).text.toLowerCase()).toContain("sentinel");

		// Adding a citation next to the old All Caps citation stays fast, keeps All Caps look, one Undo restores, refresh writes 0
		await h.call("h.cursorEnd");
		await h.call("h.type", { text: " " });
		await spyApp.insertCitation([picks[1]!]);
		expect(adds.at(-1)).toMatchObject({ ok: true });
		const afterAdd = await h.call<FieldInfo[]>("h.fieldInfo");
		expect(afterAdd.map((f) => f.result)).toEqual(["(1)", "(2)"]);
		expect(afterAdd[0]!.codeAllCaps).toBe(0);
		expect(afterAdd[0]!.resAllCaps).toBe(-1);
		expect((await spyApp.refreshAll()).updated).toBe(0);

		expect((await h.call<{ ok: boolean }>("h.undo", { times: 1 })).ok).toBe(true);
		const afterUndo = await spyApp.readFields();
		expect(afterUndo.filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)"]);
		expect((await spyApp.refreshAll()).updated).toBe(0);
		await h.call("h.close");
	}, 180_000);
});

d("Cursor inserts in Word stories", () => {
	let h: HarnessHost;

	beforeAll(async () => {
		const tmp = mkdtempSync(join(tmpdir(), "zn-word-insert-story-"));
		h = await HarnessHost.start({ db: join(tmp, "unused.sqlite"), settings: join(tmp, "settings.json"), cache: tmp });
		await h.call("h.start");
	}, 90_000);

	afterAll(async () => {
		// Shutdown discards the final scratch document. Keep it off the assertion deadline.
		await h?.stop();
	}, 60_000);

	test("cursor inserts reject unsupported Word stories without changing the document", async () => {
		const item = (text: string) => ({ kind: "item", code: 'ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"test"}', text });
		const bibl = { kind: "bibl", code: "ADDIN ZOTERO_BIBL {} CSL_BIBLIOGRAPHY", text: "Bibliography" };
		const state = () =>
			h.call<{ story: number; start: number; end: number; text: string; fields: number; saved: boolean }>("h.insertStoryState");
		const insert = (text: string, position?: { at: { pos: number } } | { after: { story: string; idx: number } }) =>
			h.call("doc.insert", { ...item(text), ...position });
		const fields = () => h.call<{ story: string; text: string }[]>("doc.fields");

		// Each unsupported story starts in its own scratch document.
		for (const [story, type] of [["header", 7], ["footer", 9], ["frame", 5], ["comment", 4]] as const) {
			await h.call("h.newDoc");
			await h.call("h.type", { text: "Body text" });
			await h.call("h.unsupportedInsertStory", { story });
			const before = await state();
			const body = await h.call("h.text");
			expect(before.story).toBe(type);
			expect(before.saved).toBe(true);
			for (const params of [item("Citation"), bibl]) {
				await expect(h.call("doc.insert", params)).rejects.toThrow(/Move the cursor to the document body/);
				expect(await state()).toEqual(before);
				expect(await h.call("h.text")).toEqual(body);
			}
			if (story === "header") {
				expect(await insert("At", { at: { pos: 1 } })).toEqual({ ok: true, story: "main" });
				expect(await insert("After", { after: { story: "main", idx: 1 } })).toEqual({ ok: true, story: "main" });
				expect((await fields()).map((f) => f.text)).toEqual(["At", "After"]);
				const { saved: _, ...after } = await state();
				expect(after).toEqual({ story: before.story, start: before.start, end: before.end, text: before.text, fields: before.fields });
			}
			await h.call("h.close");
		}

		await h.call("h.newDoc");
		await h.call("h.type", { text: "Body text" });
		expect(await insert("Main")).toEqual({ ok: true, story: "main" });
		for (const story of ["fn", "en"]) {
			await h.call("h.noteAdd", { story });
			await h.call("h.noteSelect", { story, at: "start" });
			expect(await insert(story)).toEqual({ ok: true, story });
			expect((await fields()).filter((f) => f.story === story).map((f) => f.text)).toEqual([story]);
			await h.call("doc.select", { ref: { story: "main", idx: 1 } });
			await h.call("h.cursorEnd");
		}
		expect((await fields()).filter((f) => f.story === "main").map((f) => f.text)).toEqual(["Main"]);
	}, 90_000);
});
