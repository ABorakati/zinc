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

type FieldInfo = { idx: number; codeRevisions: number; resultRevisions: number; codeLength: number; result: string; code: string };
type Revision = { type: number; text: string };

d("Track Changes and the cursor watcher in an invisible Word", () => {
	let h: HarnessHost;
	let app: App;
	const picks: Pick[] = [];

	beforeAll(async () => {
		if (!existsSync(HARNESS_EXE)) throw new Error("build the harness first: pwsh word/build.ps1 -Harness");
		// Zinc's own code builds the test library (zinc-test-library, see test-library.ts)
		const tmp = mkdtempSync(join(tmpdir(), "zn-word-track-"));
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
		// a document under review: dozens of the user's own tracked changes (separate insertions, apart from the fields)
		// (an untracked space after each one, or Word merges them into one insertion)
		for (let i = 0; i < 45; i++) {
			await h.call("h.cursor", { start: 1 });
			await h.call("h.track", { on: true });
			await h.call("h.type", { text: "y" });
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
