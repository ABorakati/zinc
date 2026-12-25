// Independent real-Word safety & parity tests for the fast citation insertion route (word/addin/ZincCommands.cs AddCitation,
// chosen by word/sidebar/src/app.ts insertThroughZinc with fallback to the older doc.insert + refreshAllInternal route).
//
// What every test checks via verifyInsert():
//   1. The new citation lands where the cursor was, with the right visible text; the reference list is right.
//   2. Everything else is unchanged: body text outside the new/updated fields, formatting, field count delta, revisions
//      (count, author, type, text), footnotes/endnotes, bookmarks, comments & anchors, table cells, headers, text boxes.
//   3. A second refresh changes nothing (updated === 0, codes/texts/revisions unchanged).
//   4. ONE undo (h.undo times: 1) restores the document exactly to its pre-insert state.
//   5. In a fresh copy of the exact same document, the fast route's result (field codes, visible texts, document preferences)
//      matches what the older route produces.
//   6. Which route was used (fast / fallback + reason / skipped + reason) is recorded and printed in one table at the end.
//      Tests NEVER fail just because a call fell back — silent fallbacks are surfaced in the report table.
//
// Off by default (starts a private invisible WINWORD.EXE). Run with:
//   cd word/sidebar && bun test/run-word-e2e.ts
// or directly (with a test zinc-cite-api running at ZN_CITE_API):
//   ZN_WORD_E2E=1 ZN_CITE_API=http://127.0.0.1:<port> bun test test/word-e2e-structure.test.ts
// With the user's own Word open, also set ZN_HARNESS_ALLOW_OTHER_WORD=1.
// Never touches data/library.sqlite; all documents live in a throwaway temp folder.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { deflateRawSync, inflateRawSync } from "node:zlib";
import { App, type DocField, type Pick } from "../src/app";
import {
	buildBiblCode,
	buildItemCode,
	CITATION_SCHEMA,
	type CitationData,
	type DocPrefs,
	jsonEqual,
	normFieldText,
	numericId,
	parseFieldCode,
	uriToKey,
} from "../src/fields";
import { HARNESS_EXE, HarnessHost } from "./harness-host";
import { buildTestLibrary } from "./test-library";

const ENABLED = process.env.ZN_WORD_E2E === "1";
const FIX = join(import.meta.dir, "..", "..", "shared", "fixtures", "cite");
const d = ENABLED ? describe : describe.skip;
const key = (i: number) => "STRC" + String(i).padStart(4, "0");

const IBID_NOTE = `<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0" default-locale="en-US"><info><title>Ibid note</title><id>http://www.zotero.org/styles/ibidnote</id><link href="http://www.zotero.org/styles/ibidnote" rel="self"/><updated>2020-01-01T00:00:00+00:00</updated></info>
<citation><layout suffix="." delimiter="; "><choose>
<if position="ibid"><text term="ibid"/></if>
<else-if position="subsequent"><group delimiter=", "><names variable="author"><name form="short"/></names><text variable="title" form="short"/></group></else-if>
<else><group delimiter=", "><names variable="author"><name form="short"/></names><text variable="title" font-style="italic"/></group></else>
</choose></layout></citation>
<bibliography><layout suffix="."><text variable="title"/></layout></bibliography></style>`;

// ================================================================ minimal pure-TS ZIP reader/writer for .docx patching

const CRC_TABLE = new Uint32Array(256);
for (let i = 0; i < 256; i++) {
	let c = i;
	for (let j = 0; j < 8; j++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
	CRC_TABLE[i] = c >>> 0;
}
function crc32(buf: Uint8Array): number {
	let c = 0xffffffff;
	for (let i = 0; i < buf.length; i++) c = CRC_TABLE[(c ^ buf[i]!) & 0xff]! ^ (c >>> 8);
	return (c ^ 0xffffffff) >>> 0;
}

interface ZipEntry {
	name: string;
	method: number;
	flags: number;
	modTime: number;
	modDate: number;
	crc: number;
	compSize: number;
	uncompSize: number;
	extAttr: number;
	raw: Uint8Array;
	modified?: Uint8Array;
}

function readZip(bytes: Uint8Array): Map<string, ZipEntry> {
	const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
	let eocd = -1;
	const minOff = Math.max(0, bytes.length - 65557);
	for (let i = bytes.length - 22; i >= minOff; i--) {
		if (view.getUint32(i, true) === 0x06054b50) {
			eocd = i;
			break;
		}
	}
	if (eocd < 0) throw new Error("invalid .docx: EOCD not found");
	const total = view.getUint16(eocd + 10, true);
	let cdOff = view.getUint32(eocd + 16, true);
	const out = new Map<string, ZipEntry>();
	const dec = new TextDecoder();
	for (let i = 0; i < total; i++) {
		if (view.getUint32(cdOff, true) !== 0x02014b50) throw new Error("invalid .docx: bad central dir entry");
		const flags = view.getUint16(cdOff + 8, true);
		const method = view.getUint16(cdOff + 10, true);
		const modTime = view.getUint16(cdOff + 12, true);
		const modDate = view.getUint16(cdOff + 14, true);
		const crc = view.getUint32(cdOff + 16, true);
		const compSize = view.getUint32(cdOff + 20, true);
		const uncompSize = view.getUint32(cdOff + 24, true);
		const nameLen = view.getUint16(cdOff + 28, true);
		const extraLen = view.getUint16(cdOff + 30, true);
		const commentLen = view.getUint16(cdOff + 32, true);
		const extAttr = view.getUint32(cdOff + 38, true);
		const localOff = view.getUint32(cdOff + 42, true);
		const name = dec.decode(bytes.subarray(cdOff + 46, cdOff + 46 + nameLen));
		cdOff += 46 + nameLen + extraLen + commentLen;
		if (view.getUint32(localOff, true) !== 0x04034b50) throw new Error(`invalid .docx: bad local header for ${name}`);
		const lNameLen = view.getUint16(localOff + 26, true);
		const lExtraLen = view.getUint16(localOff + 28, true);
		const dataStart = localOff + 30 + lNameLen + lExtraLen;
		const raw = bytes.subarray(dataStart, dataStart + compSize);
		out.set(name, { name, method, flags, modTime, modDate, crc, compSize, uncompSize, extAttr, raw });
	}
	return out;
}

function zipGetText(zip: Map<string, ZipEntry>, name: string): string | null {
	const e = zip.get(name);
	if (!e) return null;
	const plain = e.modified ? e.modified : e.method === 0 ? e.raw : inflateRawSync(e.raw);
	return new TextDecoder().decode(plain);
}

function zipSetText(zip: Map<string, ZipEntry>, name: string, text: string): void {
	const data = new TextEncoder().encode(text);
	const existing = zip.get(name);
	if (existing) {
		existing.modified = data;
	} else {
		zip.set(name, {
			name,
			method: 8,
			flags: 0,
			modTime: 0,
			modDate: 0x5421,
			crc: 0,
			compSize: 0,
			uncompSize: data.length,
			extAttr: 0,
			raw: new Uint8Array(0),
			modified: data,
		});
	}
}

function writeZip(zip: Map<string, ZipEntry>): Uint8Array {
	const enc = new TextEncoder();
	const locals: Uint8Array[] = [];
	const centrals: Uint8Array[] = [];
	let offset = 0;
	for (const e of zip.values()) {
		const nameBytes = enc.encode(e.name);
		let method = e.method;
		let flags = e.flags;
		let crc = e.crc;
		let compData = e.raw;
		let uncompSize = e.uncompSize;
		if (e.modified) {
			method = 8;
			flags = 0;
			crc = crc32(e.modified);
			compData = deflateRawSync(e.modified);
			uncompSize = e.modified.length;
		}
		const local = new Uint8Array(30 + nameBytes.length);
		const lv = new DataView(local.buffer);
		lv.setUint32(0, 0x04034b50, true);
		lv.setUint16(4, 20, true);
		lv.setUint16(6, flags, true);
		lv.setUint16(8, method, true);
		lv.setUint16(10, e.modTime, true);
		lv.setUint16(12, e.modDate, true);
		lv.setUint32(14, crc, true);
		lv.setUint32(18, compData.length, true);
		lv.setUint32(22, uncompSize, true);
		lv.setUint16(26, nameBytes.length, true);
		lv.setUint16(28, 0, true);
		local.set(nameBytes, 30);
		locals.push(local, compData);

		const cd = new Uint8Array(46 + nameBytes.length);
		const cv = new DataView(cd.buffer);
		cv.setUint32(0, 0x02014b50, true);
		cv.setUint16(4, 20, true);
		cv.setUint16(6, 20, true);
		cv.setUint16(8, flags, true);
		cv.setUint16(10, method, true);
		cv.setUint16(12, e.modTime, true);
		cv.setUint16(14, e.modDate, true);
		cv.setUint32(16, crc, true);
		cv.setUint32(20, compData.length, true);
		cv.setUint32(24, uncompSize, true);
		cv.setUint16(28, nameBytes.length, true);
		cv.setUint16(30, 0, true);
		cv.setUint16(32, 0, true);
		cv.setUint16(34, 0, true);
		cv.setUint16(36, 0, true);
		cv.setUint32(38, e.extAttr, true);
		cv.setUint32(42, offset, true);
		cd.set(nameBytes, 46);
		centrals.push(cd);

		offset += local.length + compData.length;
	}
	const cdSize = centrals.reduce((s, a) => s + a.length, 0);
	const eocd = new Uint8Array(22);
	const ev = new DataView(eocd.buffer);
	ev.setUint32(0, 0x06054b50, true);
	ev.setUint16(8, zip.size, true);
	ev.setUint16(10, zip.size, true);
	ev.setUint32(12, cdSize, true);
	ev.setUint32(16, offset, true);

	const totalLen = offset + cdSize + eocd.length;
	const out = new Uint8Array(totalLen);
	let pos = 0;
	for (const c of locals) {
		out.set(c, pos);
		pos += c.length;
	}
	for (const c of centrals) {
		out.set(c, pos);
		pos += c.length;
	}
	out.set(eocd, pos);
	return out;
}

/** Open a .docx, let `fn` mutate its XML entries, and write it to `outPath`. */
function patchDocx(srcPath: string, outPath: string, fn: (zip: Map<string, ZipEntry>) => void): void {
	const zip = readZip(readFileSync(srcPath));
	fn(zip);
	writeFileSync(outPath, writeZip(zip));
}

function xmlEscape(s: string): string {
	return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

function xmlUnescape(s: string): string {
	return s
		.replace(/&lt;/g, "<")
		.replace(/&gt;/g, ">")
		.replace(/&quot;/g, '"')
		.replace(/&apos;/g, "'")
		.replace(/&#x([0-9a-f]+);/gi, (_, h: string) => String.fromCodePoint(parseInt(h, 16)))
		.replace(/&#(\d+);/g, (_, dec: string) => String.fromCodePoint(parseInt(dec, 10)))
		.replace(/&amp;/g, "&");
}

function attrOf(attrs: string, name: string): string {
	const m = new RegExp(`\\b${name.replace(":", "\\:")}="([^"]*)"`).exec(attrs);
	return m ? xmlUnescape(m[1]!) : "";
}

function ensureContentTypeOverride(zip: Map<string, ZipEntry>, partName: string, contentType: string): void {
	const xml = zipGetText(zip, "[Content_Types].xml");
	if (!xml) throw new Error("[Content_Types].xml missing");
	if (xml.includes(`PartName="${partName}"`)) return;
	const tag = `<Override PartName="${partName}" ContentType="${contentType}"/>`;
	zipSetText(zip, "[Content_Types].xml", xml.replace("</Types>", tag + "</Types>"));
}

function ensureDocumentRel(zip: Map<string, ZipEntry>, relId: string, relType: string, target: string): string {
	const path = "word/_rels/document.xml.rels";
	const xml = zipGetText(zip, path);
	if (!xml) throw new Error(`${path} missing`);
	const existing = new RegExp(`<Relationship[^>]*Type="${relType.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}"[^>]*Id="([^"]+)"`).exec(xml);
	if (existing) return existing[1]!;
	let id = relId;
	while (xml.includes(`Id="${id}"`)) id += "x";
	const tag = `<Relationship Id="${id}" Type="${relType}" Target="${target}"/>`;
	zipSetText(zip, path, xml.replace("</Relationships>", tag + "</Relationships>"));
	return id;
}

function insertBeforeSectPr(docXml: string, snippet: string): string {
	const idx = docXml.lastIndexOf("<w:sectPr");
	if (idx < 0) throw new Error("no <w:sectPr> in document.xml");
	return docXml.slice(0, idx) + snippet + docXml.slice(idx);
}

/** Build OOXML runs for a complex Word field (optional prefix/suffix space preserved). */
function fieldRunsXml(code: string, resultText: string, opts: { deleted?: { id: number; author: string }; inserted?: { id: number; author: string } } = {}): string {
	const instrTag = opts.deleted ? "w:delInstrText" : "w:instrText";
	const textTag = opts.deleted ? "w:delText" : "w:t";
	const inner =
		`<w:r><w:fldChar w:fldCharType="begin"/></w:r>` +
		`<w:r><${instrTag} xml:space="preserve"> ${xmlEscape(code.trim())} </${instrTag}></w:r>` +
		`<w:r><w:fldChar w:fldCharType="separate"/></w:r>` +
		`<w:r><${textTag} xml:space="preserve">${xmlEscape(resultText)}</${textTag}></w:r>` +
		`<w:r><w:fldChar w:fldCharType="end"/></w:r>`;
	if (opts.deleted) return `<w:del w:id="${opts.deleted.id}" w:author="${xmlEscape(opts.deleted.author)}" w:date="2026-01-12T10:00:00Z">${inner}</w:del>`;
	if (opts.inserted) return `<w:ins w:id="${opts.inserted.id}" w:author="${xmlEscape(opts.inserted.author)}" w:date="2026-01-12T10:00:00Z">${inner}</w:ins>`;
	return inner;
}

function libraryItemCode(cid: string, pick: Pick, shown = "(1)"): string {
	const nid = pick.key ? numericId(pick.key) : typeof pick.csl.id === "number" ? pick.csl.id : numericId(pick.cslId);
	const data: CitationData = {
		citationID: cid,
		properties: { formattedCitation: shown, plainCitation: shown, noteIndex: 0 },
		citationItems: [
			{
				id: nid,
				uris: pick.uris,
				itemData: { ...pick.csl, id: nid },
			},
		],
		schema: CITATION_SCHEMA,
	};
	return buildItemCode(data);
}

/** Find the byte span [start, end) of the nth (0-based) outermost top-level Zotero item field (or bibl field) in XML. */
function findFieldSpan(xml: string, kind: "item" | "bibl", nth = 0): { start: number; end: number; code: string; xml: string } | null {
	let depth = 0;
	let openStart = -1;
	let openCode = "";
	let inResult = false;
	let seen = 0;
	const re = /<w:r\b[^>]*>([\s\S]*?)<\/w:r>|<w:r\b[^>]*\/>/g;
	for (let m: RegExpExecArray | null; (m = re.exec(xml)); ) {
		const body = m[1] ?? "";
		const fc = /<w:fldChar\b[^>]*w:fldCharType="(begin|separate|end)"/.exec(body)?.[1];
		if (fc === "begin") {
			if (depth === 0) {
				openStart = m.index;
				openCode = "";
				inResult = false;
			}
			depth++;
		} else if (fc === "separate") {
			if (depth === 1) inResult = true;
		} else if (fc === "end") {
			depth--;
			if (depth === 0 && openStart >= 0) {
				const parsed = parseFieldCode(xmlUnescape(openCode));
				if (parsed && parsed.kind === kind) {
					if (seen === nth) {
						const end = m.index + m[0].length;
						return { start: openStart, end, code: xmlUnescape(openCode), xml: xml.slice(openStart, end) };
					}
					seen++;
				}
				openStart = -1;
			}
		} else if (depth === 1 && !inResult) {
			for (const it of body.matchAll(/<w:instrText\b[^>]*>([\s\S]*?)<\/w:instrText>/g)) openCode += it[1]!;
		}
	}
	return null;
}

// ================================================================ Flat OPC XML inspection (read-only snapshot)

type RevRec = { part: string; type: string; author: string; date: string; text: string };
type BookmarkRec = { id: string; name: string };
type CommentRec = { id: string; author: string; text: string };
type CommentAnchor = { kind: "start" | "end" | "ref"; id: string };
type TableCellSnap = { row: number; col: number; gridSpan: number; vMerge: string; text: string; nestedTables: number };
type TableSnap = { index: number; cells: TableCellSnap[] };

interface Snapshot {
	bodyText: string;
	fieldCount: number;
	fields: DocField[];
	fieldInfo: { idx: number; type: number; showCodes: boolean; codeRevisions: number; resultRevisions: number; codeLength: number; result: string }[];
	prefsXml: string | null;
	prefs: DocPrefs | null;
	footnotes: number;
	endnotes: number;
	trackOn: boolean;
	revisions: RevRec[];
	wordRevisionsCount: number;
	bookmarks: BookmarkRec[];
	comments: CommentRec[];
	commentAnchors: CommentAnchor[];
	tables: TableSnap[];
	headers: Record<string, string>;
	footers: Record<string, string>;
	textboxes: string[];
	contentControls: number;
	equations: number;
	hiddenRuns: string[];
	rtlParas: number;
	columns: string[];
	sectionCount: number;
	hasParts: { comments: boolean; headers: boolean; footers: boolean };
	bibStyle: { firstLineIndent: number; leftIndent: number; lineSpacing: number; spaceAfter: number; tabs: number[] } | null;
	/** raw Flat OPC XML for exact undo verification */
	docXml: string;
	/** simplified formatting fingerprint outside field results */
	nonFieldFmt: string;
}

function parseOpcParts(pkg: string): Map<string, string> {
	const out = new Map<string, string>();
	const re = /<pkg:part[^>]*pkg:name="([^"]+)"[^>]*>[\s\S]*?<pkg:xmlData>([\s\S]*?)<\/pkg:xmlData>[\s\S]*?<\/pkg:part>/g;
	for (let m: RegExpExecArray | null; (m = re.exec(pkg)); ) out.set(m[1]!, m[2]!);
	return out;
}

function extractText(xml: string, includeDel = false): string {
	const parts: string[] = [];
	const re = includeDel
		? /<w:t\b[^>]*>([\s\S]*?)<\/w:t>|<w:delText\b[^>]*>([\s\S]*?)<\/w:delText>|<w:tab\/>|<\/w:p>/g
		: /<w:t\b[^>]*>([\s\S]*?)<\/w:t>|<w:tab\/>|<\/w:p>/g;
	for (let m: RegExpExecArray | null; (m = re.exec(xml)); ) {
		if (m[0] === "</w:p>") parts.push("\n");
		else if (m[0] === "<w:tab/>") parts.push("\t");
		else parts.push(xmlUnescape(m[1] ?? m[2] ?? ""));
	}
	return parts.join("");
}

function extractRevisionsFromPart(partName: string, xml: string): RevRec[] {
	const out: RevRec[] = [];
	// Match simple revision elements without nesting collisions by scanning tags with a stack
	const re = /<(\/?)w:(ins|del|rPrChange|pPrChange|tblPrChange|trPrChange|tcPrChange|sectPrChange|moveFrom|moveTo)\b([^>]*)(\/?)>/g;
	const stack: { type: string; author: string; date: string; start: number }[] = [];
	for (let m: RegExpExecArray | null; (m = re.exec(xml)); ) {
		const isClose = m[1] === "/";
		const type = m[2]!;
		const attrs = m[3] ?? "";
		const selfClose = m[4] === "/";
		if (isClose) {
			for (let i = stack.length - 1; i >= 0; i--) {
				if (stack[i]!.type === type) {
					const top = stack.splice(i, 1)[0]!;
					const inner = xml.slice(top.start, m.index);
					out.push({
						part: partName,
						type: top.type,
						author: top.author,
						date: top.date,
						text: extractText(inner, true).replace(/\n+/g, " ").trim(),
					});
					break;
				}
			}
		} else if (selfClose) {
			out.push({ part: partName, type, author: attrOf(attrs, "w:author"), date: attrOf(attrs, "w:date"), text: "" });
		} else {
			stack.push({ type, author: attrOf(attrs, "w:author"), date: attrOf(attrs, "w:date"), start: m.index + m[0].length });
		}
	}
	return out;
}

function extractBookmarks(xml: string): BookmarkRec[] {
	const out: BookmarkRec[] = [];
	for (const m of xml.matchAll(/<w:bookmarkStart\b([^>]*)\/>/g)) {
		const name = attrOf(m[1]!, "w:name");
		if (name === "_GoBack") continue; // Word's transient cursor bookmark
		out.push({ id: attrOf(m[1]!, "w:id"), name });
	}
	return out;
}

function extractComments(xml: string): CommentRec[] {
	const out: CommentRec[] = [];
	for (const m of xml.matchAll(/<w:comment\b([^>]*)>([\s\S]*?)<\/w:comment>/g)) {
		out.push({ id: attrOf(m[1]!, "w:id"), author: attrOf(m[1]!, "w:author"), text: extractText(m[2]!).trim() });
	}
	return out;
}

function extractCommentAnchors(xml: string): CommentAnchor[] {
	const out: CommentAnchor[] = [];
	for (const m of xml.matchAll(/<w:(commentRangeStart|commentRangeEnd|commentReference)\b([^>]*)\/>/g)) {
		const kind = m[1] === "commentRangeStart" ? "start" : m[1] === "commentRangeEnd" ? "end" : "ref";
		out.push({ kind, id: attrOf(m[2]!, "w:id") });
	}
	return out;
}

/** Extract top-level tables and each direct row/cell (nested tables counted + flattened text recorded). */
function extractTables(docXml: string): TableSnap[] {
	const tables: TableSnap[] = [];
	const bodyMatch = /<w:body\b[^>]*>([\s\S]*)<\/w:body>/.exec(docXml);
	const body = bodyMatch ? bodyMatch[1]! : docXml;
	// Walk <w:tbl> nesting
	const re = /<(\/?)w:tbl\b[^>]*>/g;
	let depth = 0;
	let tblStart = -1;
	const topTbls: string[] = [];
	for (let m: RegExpExecArray | null; (m = re.exec(body)); ) {
		if (m[1] !== "/") {
			if (depth === 0) tblStart = m.index;
			depth++;
		} else {
			depth--;
			if (depth === 0 && tblStart >= 0) {
				topTbls.push(body.slice(tblStart, m.index + m[0].length));
				tblStart = -1;
			}
		}
	}
	topTbls.forEach((tblXml, index) => {
		const cells: TableCellSnap[] = [];
		// Collect direct <w:tr> blocks (depth 1 inside this tbl)
		const inner = tblXml.replace(/^<w:tbl\b[^>]*>/, "").replace(/<\/w:tbl>$/, "");
		const trRe = /<(\/?)w:(tbl|tr)\b[^>]*>/g;
		let td = 0;
		let trStart = -1;
		const rows: string[] = [];
		for (let m: RegExpExecArray | null; (m = trRe.exec(inner)); ) {
			const isClose = m[1] === "/";
			const tag = m[2]!;
			if (tag === "tbl") td += isClose ? -1 : 1;
			else if (td === 0) {
				if (!isClose) trStart = m.index;
				else if (trStart >= 0) {
					rows.push(inner.slice(trStart, m.index + m[0].length));
					trStart = -1;
				}
			}
		}
		rows.forEach((rowXml, rIdx) => {
			const tcRe = /<(\/?)w:(tbl|tc)\b[^>]*>/g;
			let nd = 0;
			let tcStart = -1;
			let cIdx = 0;
			for (let m: RegExpExecArray | null; (m = tcRe.exec(rowXml)); ) {
				const isClose = m[1] === "/";
				const tag = m[2]!;
				if (tag === "tbl") nd += isClose ? -1 : 1;
				else if (nd === 0) {
					if (!isClose) tcStart = m.index;
					else if (tcStart >= 0) {
						const tcXml = rowXml.slice(tcStart, m.index + m[0].length);
						const tcPr = /<w:tcPr>([\s\S]*?)<\/w:tcPr>/.exec(tcXml)?.[1] ?? "";
						const spanM = /<w:gridSpan\s+w:val="(\d+)"/.exec(tcPr);
						const gridSpan = spanM ? Number(spanM[1]) : 1;
						const vMergeM = /<w:vMerge(?:\s+w:val="([^"]*)")?\s*\/>/.exec(tcPr);
						const vMerge = vMergeM ? (vMergeM[1] ?? "continue") : "";
						const nestedTables = (tcXml.match(/<w:tbl\b/g) ?? []).length;
						cells.push({
							row: rIdx + 1,
							col: ++cIdx,
							gridSpan,
							vMerge,
							text: extractText(tcXml).replace(/\n+/g, " ").trim(),
							nestedTables,
						});
						tcStart = -1;
					}
				}
			}
		});
		tables.push({ index: index + 1, cells });
	});
	return tables;
}

function extractTextboxes(docXml: string): string[] {
	return [...docXml.matchAll(/<w:txbxContent\b[^>]*>([\s\S]*?)<\/w:txbxContent>/g)].map((m) => m[1]!);
}

/** Fingerprint of run formatting (bold/italic/underline/vanish/rtl) and text outside every Zotero field. */
function nonFieldFormatFingerprint(docXml: string): string {
	// Strip Zotero fields (outermost) so citation/bib updates don't perturb the surrounding formatting check
	let out = docXml.replace(/<w:txbxContent\b[\s\S]*?<\/w:txbxContent>/g, "<TXBX/>");
	const re = /<w:r\b[^>]*>([\s\S]*?)<\/w:r>|<w:r\b[^>]*\/>/g;
	let depth = 0;
	let zDepth = 0;
	let code = "";
	let inRes = false;
	const tokens: string[] = [];
	const openStack: boolean[] = [];
	for (let m: RegExpExecArray | null; (m = re.exec(out)); ) {
		const body = m[1] ?? "";
		const fc = /<w:fldChar\b[^>]*w:fldCharType="(begin|separate|end)"/.exec(body)?.[1];
		if (fc === "begin") {
			depth++;
			openStack.push(false);
			if (depth === 1) {
				code = "";
				inRes = false;
			}
			continue;
		}
		if (fc === "separate") {
			if (depth === 1) {
				inRes = true;
				const isZ = /ADDIN\s+ZOTERO_/.test(xmlUnescape(code));
				openStack[0] = isZ;
				if (isZ) zDepth = 1;
			}
			continue;
		}
		if (fc === "end") {
			const wasZ = openStack.pop() ?? false;
			if (wasZ && zDepth > 0) zDepth--;
			depth = Math.max(0, depth - 1);
			if (depth === 0) zDepth = 0;
			continue;
		}
		if (depth === 1 && !inRes) {
			for (const it of body.matchAll(/<w:instrText\b[^>]*>([\s\S]*?)<\/w:instrText>/g)) code += it[1]!;
			continue;
		}
		if (zDepth > 0) continue;
		const rpr = /<w:rPr>([\s\S]*?)<\/w:rPr>/.exec(body)?.[1] ?? "";
		const flags = [
			/<w:b(?:\s+w:val="(?:1|true)")?\s*\/>/.test(rpr) ? "b" : "",
			/<w:i(?:\s+w:val="(?:1|true)")?\s*\/>/.test(rpr) ? "i" : "",
			/<w:vanish(?:\s+w:val="(?:1|true)")?\s*\/>/.test(rpr) ? "v" : "",
			/<w:rtl(?:\s+w:val="(?:1|true)")?\s*\/>/.test(rpr) ? "r" : "",
		].join("");
		const txt = extractText(body);
		if (txt) {
			const prev = tokens.length ? tokens[tokens.length - 1]! : null;
			const sep = prev ? prev.indexOf(":") : -1;
			if (prev && prev.slice(0, sep) === flags) tokens[tokens.length - 1] = `${flags}:${prev.slice(sep + 1)}${txt}`;
			else tokens.push(`${flags}:${txt}`);
		}
	}
	return tokens.join("|");
}

const stripRsids = (xml: string) => xml.replace(/\s+w:rsid[A-Za-z0-9]*="[^"]*"/g, "");
const normPartMap = (m: Record<string, string>) => Object.fromEntries(Object.entries(m).map(([k, v]) => [k, stripRsids(v)]));

function replaceFieldEnd(fieldXml: string, insertBeforeEnd: string): string {
	const m = /<w:r\b[^>]*>(?:(?!<\/w:r>)[\s\S])*?fldCharType="end"[\s\S]*?<\/w:r>$/.exec(fieldXml);
	if (!m) throw new Error("field end run not found");
	return fieldXml.slice(0, m.index) + insertBeforeEnd + fieldXml.slice(m.index);
}

/** Replace the first <w:r>...</w:r> containing exact text `needle` inside a field XML fragment. */
function replaceFieldTextRun(fieldXml: string, needle: string, replacementRunsXml: string): string {
	const re = /<w:r\b[^>]*>(?:(?!<\/w:r>)[\s\S])*?<w:t\b[^>]*>([\s\S]*?)<\/w:t>(?:(?!<\/w:r>)[\s\S])*?<\/w:r>/g;
	for (let m: RegExpExecArray | null; (m = re.exec(fieldXml)); ) {
		if (xmlUnescape(m[1]!) === needle) {
			return fieldXml.slice(0, m.index) + replacementRunsXml + fieldXml.slice(m.index + m[0].length);
		}
	}
	throw new Error(`could not find field text run "${needle}"`);
}

// ================================================================ Route tracking & report table

interface RouteRecord {
	test: string;
	label: string;
	route: "fast" | "fallback" | "skipped" | "error";
	reason: string;
	result?: "pass" | "fail" | "waiting";
	secs?: number;
	note?: string;
}

const routeLog: RouteRecord[] = [];

// ================================================================ Test suite

d("fast AddCitation structural safety & old-route parity in an invisible Word", () => {
	let h: HarnessHost;
	let app: App;
	let picks: Pick[] = [];
	let tmp = "";
	let currentTestName = "";

	const wrapHostForRoute = (base: HarnessHost, mode: "normal" | "forceOld"): { host: HarnessHost; getRoute: () => RouteRecord } => {
		let rec: RouteRecord = { test: currentTestName, label: "", route: "skipped", reason: "not invoked (precondition in app.ts)" };
		const wrapped = Object.create(base) as HarnessHost;
		wrapped.call = async <T = any>(method: string, params: Record<string, unknown> = {}): Promise<T> => {
			if (method === "doc.addCitation") {
				if (mode === "forceOld") {
					rec = { test: currentTestName, label: "", route: "fallback", reason: "forced old route" };
					throw new Error("unknown method doc.addCitation");
				}
				try {
					const r = await base.call<{ ok: boolean; reason?: string }>(method, params);
					rec = r.ok
						? { test: currentTestName, label: "", route: "fast", reason: "" }
						: { test: currentTestName, label: "", route: "fallback", reason: r.reason ?? "ok:false (no reason)" };
					return r as T;
				} catch (e) {
					rec = { test: currentTestName, label: "", route: "error", reason: e instanceof Error ? e.message : String(e) };
					throw e;
				}
			}
			return base.call<T>(method, params);
		};
		return { host: wrapped, getRoute: () => rec };
	};

	const questionsSeen = async (): Promise<string[]> => (await h.call<{ seen: string[] }>("h.questions")).seen;

	async function snapshot(): Promise<Snapshot> {
		const [textRes, fieldCountRes, fields, fieldInfo, state, fnRes, enRes, trackRes, revsRes, docXmlRes] = await Promise.all([
			h.call<{ text: string }>("h.text"),
			h.call<{ count: number }>("h.fieldCount"),
			app.readFields(),
			h.call<Snapshot["fieldInfo"]>("h.fieldInfo"),
			app.docState(),
			h.call<{ count: number }>("h.footnotes"),
			h.call<{ count: number }>("h.endnotes"),
			h.call<{ on: boolean }>("h.track"),
			h.call<{ type: number; text: string }[]>("h.revisions"),
			h.call<{ xml: string }>("h.docXml"),
		]);
		const parts = parseOpcParts(docXmlRes.xml);
		const docXml = parts.get("/word/document.xml") ?? docXmlRes.xml;
		const commentsXml = parts.get("/word/comments.xml") ?? null;
		const headers: Record<string, string> = {};
		const footers: Record<string, string> = {};
		for (const [name, xml] of parts) {
			if (/^\/word\/header\d+\.xml$/.test(name)) headers[name] = xml;
			if (/^\/word\/footer\d+\.xml$/.test(name)) footers[name] = xml;
		}
		const revisions: RevRec[] = [];
		for (const [name, xml] of parts) {
			if (name === "/word/document.xml" || name === "/word/footnotes.xml" || name === "/word/endnotes.xml") {
				revisions.push(...extractRevisionsFromPart(name, xml));
			}
		}
		const hasBibl = fields.some((f) => f.kind === "bibl");
		let bibStyle: Snapshot["bibStyle"] = null;
		if (hasBibl) {
			try {
				bibStyle = await h.call<NonNullable<Snapshot["bibStyle"]>>("h.biblStyle");
			} catch {
				bibStyle = null;
			}
		}
		const hiddenRuns = [...docXml.matchAll(/<w:r\b[^>]*>(?:(?!<\/w:r>)[\s\S])*?<w:vanish\b[^>]*\/>(?:(?!<\/w:r>)[\s\S])*?<\/w:r>/g)].map((m) =>
			extractText(m[0]),
		);
		const rtlParas = (docXml.match(/<w:bidi(?:\s+w:val="(?:1|true)")?\s*\/>/g) ?? []).length;
		const columns = [...docXml.matchAll(/<w:cols\b([^>]*)\/>/g)].map((m) => m[1]!.trim());
		const sectionCount = (docXml.match(/<w:sectPr\b/g) ?? []).length;
		const contentControls = (docXml.match(/<w:sdt\b/g) ?? []).length;
		const equations = (docXml.match(/<m:oMath\b/g) ?? []).length;

		return {
			bodyText: textRes.text,
			fieldCount: fieldCountRes.count,
			fields,
			fieldInfo,
			prefsXml: state.prefsXml ?? null,
			prefs: state.prefs,
			footnotes: fnRes.count,
			endnotes: enRes.count,
			trackOn: trackRes.on,
			revisions,
			wordRevisionsCount: revsRes.length,
			bookmarks: extractBookmarks(docXml),
			comments: commentsXml ? extractComments(commentsXml) : [],
			commentAnchors: extractCommentAnchors(docXml),
			tables: extractTables(docXml),
			headers,
			footers,
			textboxes: extractTextboxes(docXml),
			contentControls,
			equations,
			hiddenRuns,
			rtlParas,
			columns,
			sectionCount,
			hasParts: {
				comments: commentsXml !== null,
				headers: Object.keys(headers).length > 0,
				footers: Object.keys(footers).length > 0,
			},
			bibStyle,
			docXml,
			nonFieldFmt: nonFieldFormatFingerprint(docXml),
		};
	}

	/** Compare two snapshots for exact restoration after one Undo. */
	function expectRestored(before: Snapshot, afterUndo: Snapshot, label: string): void {
		expect({ label, fieldCount: afterUndo.fieldCount }).toEqual({ label, fieldCount: before.fieldCount });
		expect({ label, bodyText: normFieldText(afterUndo.bodyText) }).toEqual({ label, bodyText: normFieldText(before.bodyText) });
		expect({ label, footnotes: afterUndo.footnotes }).toEqual({ label, footnotes: before.footnotes });
		expect({ label, endnotes: afterUndo.endnotes }).toEqual({ label, endnotes: before.endnotes });
		expect({ label, bookmarks: afterUndo.bookmarks }).toEqual({ label, bookmarks: before.bookmarks });
		expect({ label, comments: afterUndo.comments }).toEqual({ label, comments: before.comments });
		expect({ label, commentAnchors: afterUndo.commentAnchors }).toEqual({ label, commentAnchors: before.commentAnchors });
		expect({ label, revisions: afterUndo.revisions }).toEqual({ label, revisions: before.revisions });
		expect({ label, tables: afterUndo.tables }).toEqual({ label, tables: before.tables });
		expect({ label, textboxes: afterUndo.textboxes.map(stripRsids) }).toEqual({ label, textboxes: before.textboxes.map(stripRsids) });
		expect({ label, headers: normPartMap(afterUndo.headers) }).toEqual({ label, headers: normPartMap(before.headers) });
		expect({ label, footers: normPartMap(afterUndo.footers) }).toEqual({ label, footers: normPartMap(before.footers) });
		// Word cannot undo CustomDocumentProperties: exclude only hasBibliography and bibliographyStyleHasBeenSet from undo comparison.
		const undoPrefs = (p: DocPrefs | null) => {
			const n = normPrefs(p);
			if (!n) return null;
			const { hasBibliography: _hb, bibliographyStyleHasBeenSet: _bs, ...rest } = n;
			return rest;
		};
		expect({ label, prefs: undoPrefs(afterUndo.prefs) }).toEqual({ label, prefs: undoPrefs(before.prefs) });
		expect({
			label,
			fields: afterUndo.fields.map((f) => ({ story: f.story, kind: f.kind, text: normFieldText(f.text), parsed: f.parsed })),
		}).toEqual({
			label,
			fields: before.fields.map((f) => ({ story: f.story, kind: f.kind, text: normFieldText(f.text), parsed: f.parsed })),
		});
	}

	/** Normalize preferences for semantic equality (only ephemeral sessionID ignored). */
	function normPrefs(p: DocPrefs | null): Record<string, unknown> | null {
		if (!p) return null;
		const { sessionID: _s, ...rest } = p as unknown as Record<string, unknown>;
		return rest;
	}

	/** Normalize a parsed field code for fast-vs-old parity: ephemeral citationID & numeric id of newly added field(s) ignored. */
	function normFieldParsed(f: DocField, isNew: boolean): unknown {
		if (!f.parsed) return null;
		if (f.parsed.kind === "bibl") return { kind: "bibl", data: f.parsed.data };
		const d = f.parsed.data;
		const items = d.citationItems.map((ci) => {
			const { id: _id, itemData, ...rest } = ci as Record<string, unknown>;
			const normItemData = itemData ? { ...(itemData as Record<string, unknown>), id: undefined } : undefined;
			return { ...rest, ...(isNew ? {} : { id: _id }), ...(normItemData ? { itemData: normItemData } : {}) };
		});
		return {
			kind: "item",
			citationID: isNew ? "<NEW>" : d.citationID,
			properties: d.properties,
			citationItems: items,
			schema: d.schema,
		};
	}

	/** Compare the fast-route snapshot with the older-route snapshot on an identical starting document. */
	function expectParityWithOld(
		fastSnap: Snapshot,
		oldSnap: Snapshot,
		beforeIds: Set<string>,
		label: string,
		opts: { ignoreFieldCodeDiff?: boolean } = {},
	): void {
		expect({ label, fieldCount: fastSnap.fieldCount }).toEqual({ label, fieldCount: oldSnap.fieldCount });
		expect({ label, prefs: normPrefs(fastSnap.prefs) }).toEqual({ label, prefs: normPrefs(oldSnap.prefs) });
		expect({
			label,
			texts: fastSnap.fields.map((f) => ({ story: f.story, kind: f.kind, text: normFieldText(f.text) })),
		}).toEqual({
			label,
			texts: oldSnap.fields.map((f) => ({ story: f.story, kind: f.kind, text: normFieldText(f.text) })),
		});
		if (!opts.ignoreFieldCodeDiff) {
			const norm = (s: Snapshot) =>
				s.fields.map((f) => {
					const cid = f.parsed?.kind === "item" ? f.parsed.data.citationID : "";
					const isNew = f.kind === "item" && !beforeIds.has(cid);
					return normFieldParsed(f, isNew);
				});
			const fn = norm(fastSnap);
			const on = norm(oldSnap);
			expect({ label, codesEqual: jsonEqual(fn, on), fast: jsonEqual(fn, on) ? undefined : fn, old: jsonEqual(fn, on) ? undefined : on }).toEqual({
				label,
				codesEqual: true,
				fast: undefined,
				old: undefined,
			});
		}
	}

	/** Check invariants that must hold outside the inserted/updated fields. */
	function expectUnchangedExtras(
		before: Snapshot,
		after: Snapshot,
		label: string,
		opts: {
			allowNewNote?: boolean;
			allowTrackInsert?: boolean;
			allowTrackToggle?: boolean;
			allowFieldFmtChange?: boolean;
			expectedRevisions?: (before: RevRec[]) => RevRec[];
		} = {},
	): void {
		expect({ label, bookmarks: after.bookmarks }).toEqual({ label, bookmarks: before.bookmarks });
		expect({ label, comments: after.comments }).toEqual({ label, comments: before.comments });
		expect({ label, commentAnchors: after.commentAnchors }).toEqual({ label, commentAnchors: before.commentAnchors });
		expect({ label, headers: normPartMap(after.headers) }).toEqual({ label, headers: normPartMap(before.headers) });
		expect({ label, footers: normPartMap(after.footers) }).toEqual({ label, footers: normPartMap(before.footers) });
		expect({ label, textboxes: after.textboxes.map(stripRsids) }).toEqual({ label, textboxes: before.textboxes.map(stripRsids) });
		expect({ label, contentControls: after.contentControls }).toEqual({ label, contentControls: before.contentControls });
		expect({ label, equations: after.equations }).toEqual({ label, equations: before.equations });
		expect({ label, hiddenRuns: after.hiddenRuns }).toEqual({ label, hiddenRuns: before.hiddenRuns });
		expect({ label, rtlParas: after.rtlParas }).toEqual({ label, rtlParas: before.rtlParas });
		expect({ label, columns: after.columns }).toEqual({ label, columns: before.columns });
		expect({ label, sectionCount: after.sectionCount }).toEqual({ label, sectionCount: before.sectionCount });
		if (!opts.allowNewNote) {
			expect({ label, footnotes: after.footnotes }).toEqual({ label, footnotes: before.footnotes });
			expect({ label, endnotes: after.endnotes }).toEqual({ label, endnotes: before.endnotes });
		}
		// Revisions: exact match unless tracking was ON (in which case only non-JSON insertions may be added)
		if (!opts.allowTrackInsert) {
			const wantRevs = opts.expectedRevisions ? opts.expectedRevisions(before.revisions) : before.revisions;
			expect({ label, revisions: after.revisions }).toEqual({ label, revisions: wantRevs });
		} else {
			expect(after.revisions.every((r) => !/CSL_CITATION|ZOTERO_ITEM|ZOTERO_BIBL|citationID/.test(r.text))).toBe(true);
			// Every revision that existed before (author + type + text) must still be present
			const multiset = (list: RevRec[]) => {
				const m = new Map<string, number>();
				for (const r of list) {
					const k = `${r.part}|${r.type}|${r.author}|${r.text}`;
					m.set(k, (m.get(k) ?? 0) + 1);
				}
				return m;
			};
			const bm = multiset(before.revisions);
			const am = multiset(after.revisions);
			for (const [k, cnt] of bm) expect({ label, revKey: k, kept: (am.get(k) ?? 0) >= cnt }).toEqual({ label, revKey: k, kept: true });
		}
		if (!opts.allowTrackToggle) expect({ label, trackOn: after.trackOn }).toEqual({ label, trackOn: before.trackOn });
		if (!opts.allowFieldFmtChange) {
			expect({ label, nonFieldFmt: after.nonFieldFmt }).toEqual({ label, nonFieldFmt: before.nonFieldFmt });
		}
	}

	let copySeq = 0;
	const copyDoc = (src: string): string => {
		const dst = join(tmp, `run-${++copySeq}.docx`);
		cpSync(src, dst);
		return dst;
	};

	interface VerifyOpts {
		label: string;
		/** Path to a saved baseline .docx that will be opened twice (once for fast/normal route, once for forced old route). */
		docPath: string;
		/** Move the cursor (and optionally tweak state such as Track Changes) identically on each copy right before insert. */
		prepare: () => Promise<void>;
		/** The items to insert. */
		items: Pick[];
		/** Expected visible text of the newly inserted citation (optional). */
		expectNewText?: string;
		/** Expected texts of ALL item fields after insert (optional). */
		expectAllTexts?: string[];
		/** Extra assertions run on the fast-route `after` snapshot before refresh/undo. */
		checkAfter?: (before: Snapshot, after: Snapshot, questions: string[]) => void;
		allowNewNote?: boolean;
		allowTrackInsert?: boolean;
		allowTrackToggle?: boolean;
		allowFieldFmtChange?: boolean;
		/** Optional transform of expected revisions (count, type, author, date, text still compared strictly). */
		expectedRevisions?: (before: RevRec[]) => RevRec[];
		/** Skip idempotent refresh check (e.g. when a hand-edited field triggers a question on refresh). */
		skipRefresh?: boolean;
		/** Skip single-undo check (rarely needed). */
		skipUndo?: boolean;
		/** Skip old-route comparison (e.g. locked tracking refusal). */
		skipParity?: boolean;
		/** Optional note attached to the route report row. */
		note?: string;
		/** Optional wrapper around h.call only for the normal run (e.g., case 8 stale-doc test). */
		onBeforeAddCitation?: () => Promise<void>;
		/** Optional answer to WordDoc.Ask before inserting. */
		answerKeep?: boolean;
		/** Optional: call doc.prepare {} right before insertCitation (testing early start path). */
		withPrepare?: boolean;
		/** Mark this case as waiting for an in-progress feature in the summary table. */
		waiting?: boolean;
		/** Override ignoreFieldCodeDiff for parity check (e.g. ask-vs-keep difference on hand-edited citation). */
		ignoreFieldCodeDiff?: boolean;
		/** Expect the insert to throw a matching error (leaving the document unchanged). */
		expectThrow?: RegExp;
	}

	async function verifyInsert(opts: VerifyOpts): Promise<{ before: Snapshot; after: Snapshot; oldAfter?: Snapshot; route: RouteRecord }> {
		const caseT0 = performance.now();
		// ---- Run 1: normal (fast route attempted by app.ts)
		const fastCopy = copyDoc(opts.docPath);
		await h.call("h.open", { path: fastCopy });
		let route: RouteRecord = { test: currentTestName, label: opts.label, route: "skipped", reason: "not invoked", result: "fail", secs: 0 };
		let pushed = false;
		let before!: Snapshot;
		let after!: Snapshot;
		let oldAfter: Snapshot | undefined;
		try {
			if (opts.answerKeep !== undefined) await h.call("h.answer", { keep: opts.answerKeep });
			await opts.prepare();
			before = await snapshot();
			const qBefore = (await questionsSeen()).length;
			const beforeIds = new Set(before.fields.filter((f) => f.parsed?.kind === "item").map((f) => (f.parsed as { kind: "item"; data: CitationData }).data.citationID));
			if (opts.withPrepare) {
				await h.call("doc.prepare", {});
				await Bun.sleep(150);
			}

			const { host: fastHost, getRoute } = wrapHostForRoute(h, "normal");
			if (opts.onBeforeAddCitation) {
				const inner = fastHost.call;
				let fired = false;
				fastHost.call = async <T = any>(method: string, params: Record<string, unknown> = {}): Promise<T> => {
					if (method === "doc.addCitation" && !fired) {
						fired = true;
						await opts.onBeforeAddCitation!();
					}
					return inner<T>(method, params);
				};
			}
			const fastApp = new App(fastHost);
			await fastApp.init();

			if (opts.expectThrow) {
				await expect(fastApp.insertCitation(opts.items)).rejects.toThrow(opts.expectThrow);
				route = { ...getRoute(), label: opts.label, note: opts.note, result: "pass", secs: (performance.now() - caseT0) / 1000 };
				after = await snapshot();
				expectRestored(before, after, `${opts.label} (after refused insert)`);
				routeLog.push(route);
				pushed = true;
				return { before, after, route };
			}

			await fastApp.insertCitation(opts.items);
			route = { ...getRoute(), label: opts.label, note: opts.note, result: opts.waiting ? "waiting" : "fail", secs: 0 };
			routeLog.push(route);
			pushed = true;
			after = await snapshot();
			const qAsked = (await questionsSeen()).slice(qBefore);

			// 1. Field count delta (one new citation; +0 for bibl unless missing)
			expect({ label: opts.label, newItemFields: after.fields.filter((f) => f.kind === "item").length - before.fields.filter((f) => f.kind === "item").length }).toEqual({
				label: opts.label,
				newItemFields: 1,
			});
			const newFields = after.fields.filter(
				(f) => f.parsed?.kind === "item" && !beforeIds.has(f.parsed.data.citationID),
			);
			if (opts.expectNewText !== undefined && newFields.length === 1) {
				expect({ label: opts.label, newText: normFieldText(newFields[0]!.text) }).toEqual({
					label: opts.label,
					newText: normFieldText(opts.expectNewText),
				});
			}
			if (opts.expectAllTexts) {
				expect({ label: opts.label, allTexts: after.fields.filter((f) => f.kind === "item").map((f) => normFieldText(f.text)) }).toEqual({
					label: opts.label,
					allTexts: opts.expectAllTexts.map(normFieldText),
				});
			}
			// 2. Everything else unchanged
			expectUnchangedExtras(before, after, opts.label, {
				allowNewNote: opts.allowNewNote,
				allowTrackInsert: opts.allowTrackInsert,
				allowTrackToggle: opts.allowTrackToggle,
				allowFieldFmtChange: opts.allowFieldFmtChange,
				expectedRevisions: opts.expectedRevisions,
			});
			opts.checkAfter?.(before, after, qAsked);

			// 3. Second refresh changes nothing (run BEFORE undo, or skip if requested)
			if (!opts.skipRefresh) {
				const rep = await app.refreshAll();
				expect({ label: opts.label, secondRefreshUpdated: rep.updated }).toEqual({ label: opts.label, secondRefreshUpdated: 0 });
				const afterRefresh = await snapshot();
				expect({
					label: opts.label,
					textsAfterRefresh: afterRefresh.fields.map((f) => normFieldText(f.text)),
				}).toEqual({
					label: opts.label,
					textsAfterRefresh: after.fields.map((f) => normFieldText(f.text)),
				});
				expect({ label: opts.label, revsAfterRefresh: afterRefresh.revisions }).toEqual({
					label: opts.label,
					revsAfterRefresh: after.revisions,
				});
			}

			// 4. ONE undo restores the document exactly (only if refresh didn't add an undo record; if refresh updated=0 no record is added,
			//    still safest to check undo on a fresh copy when skipRefresh is false and we want zero interference? Actually Word records NO undo when updated=0,
			//    AND to be 100% certain ONE undo belongs strictly to insertCitation, run Undo on a clean copy if needed.)
			await h.call("h.close");
			if (!opts.skipUndo) {
				const undoCopy = copyDoc(opts.docPath);
				await h.call("h.open", { path: undoCopy });
				try {
					if (opts.answerKeep !== undefined) await h.call("h.answer", { keep: opts.answerKeep });
					await opts.prepare();
					const undoBefore = await snapshot();
					const { host: undoHost } = wrapHostForRoute(h, "normal");
					const undoApp = new App(undoHost);
					await undoApp.init();
					await undoApp.insertCitation(opts.items);
					await h.call("h.undo", { times: 1 });
					const undoAfter = await snapshot();
					expectRestored(undoBefore, undoAfter, `${opts.label} (after 1 undo)`);
				} finally {
					await h.call("h.close");
				}
			}

			// 5. Parity with the older route on a fresh copy of the exact same document
			if (!opts.skipParity) {
				const oldCopy = copyDoc(opts.docPath);
				await h.call("h.open", { path: oldCopy });
				try {
					if (opts.answerKeep !== undefined) await h.call("h.answer", { keep: opts.answerKeep });
					await opts.prepare();
					const { host: oldHost } = wrapHostForRoute(h, "forceOld");
					const oldApp = new App(oldHost);
					await oldApp.init();
					await oldApp.insertCitation(opts.items);
					oldAfter = await snapshot();
					expectParityWithOld(after, oldAfter, beforeIds, `${opts.label} (fast vs old)`, {
						ignoreFieldCodeDiff: opts.ignoreFieldCodeDiff,
					});
				} finally {
					await h.call("h.close");
				}
			}
			route.result = opts.waiting ? "waiting" : "pass";
			route.secs = (performance.now() - caseT0) / 1000;
			return { before, after, oldAfter, route };
		} finally {
			if (opts.answerKeep !== undefined) {
				try {
					await h.call("h.answer", { keep: true });
				} catch { }
			}
			if (!pushed) {
				route.secs = (performance.now() - caseT0) / 1000;
				routeLog.push(route);
			} else if (route.secs === 0) {
				route.secs = (performance.now() - caseT0) / 1000;
			}
			try {
				await h.call("h.close");
			} catch { }
		}
	}

	/** Build a saved baseline .docx via Word commands, then close it. */
	async function buildBaseDoc(name: string, build: () => Promise<void>): Promise<string> {
		const path = join(tmp, `base-${name}.docx`);
		await h.call("h.newDoc");
		try {
			await build();
			await h.call("h.saveAs", { path });
		} finally {
			await h.call("h.close");
		}
		return path;
	}

	/** Create a baseline doc with `style`, paragraphs/citations, and optional bibliography. */
	async function buildSimpleDoc(
		name: string,
		style: "vancouver" | "apa" | "ibidnote",
		entries: { before: string; items: number[]; after?: string }[],
		withBibl = true,
	): Promise<string> {
		return buildBaseDoc(name, async () => {
			await app.setStyle(style, "en-US");
			for (const e of entries) {
				if (e.before) await h.call("h.type", { text: e.before });
				if (e.items.length) await app.insertCitation(e.items.map((i) => picks[i]!));
				if (e.after) await h.call("h.type", { text: e.after });
			}
			if (withBibl) {
				await h.call("h.cursorEnd");
				await h.call("h.para");
				await app.insertBibliography();
			}
		});
	}

	const setTest = (name: string) => {
		currentTestName = name;
	};

	const moveCursorAfter = async (needle: string) => {
		const { pos } = await h.call<{ pos: number }>("doc.locate", { afterText: needle });
		await h.call("h.cursor", { start: pos });
	};

	const moveCursorBefore = async (needle: string) => {
		const { pos } = await h.call<{ pos: number }>("doc.locate", { afterText: needle });
		await h.call("h.cursor", { start: Math.max(0, pos - needle.length) });
	};

	beforeAll(async () => {
		if (!ENABLED) return;
		if (!existsSync(HARNESS_EXE)) throw new Error("build the harness first: pwsh word/build.ps1 -Harness");
		tmp = mkdtempSync(join(tmpdir(), "zn-word-struct-"));
		const dbPath = join(tmp, "lib.sqlite");
		if (process.env.ZN_STRUCT_DB && existsSync(process.env.ZN_STRUCT_DB)) {
			cpSync(process.env.ZN_STRUCT_DB, dbPath);
		} else {
			buildTestLibrary(dbPath, {
				libraryKey: "znstruct1",
				items: [
					...Array.from({ length: 8 }, (_, k) => ({
						key: key(k + 1),
						itemType: "journalArticle",
						title: `Clinical structure test study number ${k + 1}`,
						creators: [{ creatorType: "author", firstName: "Ann", lastName: `Author${k + 1}` }],
						date: String(2001 + k),
						publicationTitle: "Journal of Structure Testing",
						volume: String(10 + k),
						pages: `${k * 10 + 1}-${k * 10 + 9}`,
					})),
					// Same author & year for APA disambiguation (2020a / 2020b)
					...[9, 10].map((i) => ({
						key: key(i),
						itemType: "journalArticle",
						title: `Disambiguation outcome ${i === 9 ? "alpha" : "beta"}`,
						creators: [{ creatorType: "author", firstName: "Sam", lastName: "Same" }],
						date: "2020",
						publicationTitle: "Journal of Structure Testing",
					})),
				],
			});
		}
		const cache = join(tmp, "cache");
		mkdirSync(join(cache, "styles"), { recursive: true });
		mkdirSync(join(cache, "locales"), { recursive: true });
		for (const s of ["vancouver.csl", "apa.csl"]) cpSync(join(FIX, s), join(cache, "styles", s));
		cpSync(join(FIX, "locales-en-US.xml"), join(cache, "locales", "locales-en-US.xml"));
		writeFileSync(join(cache, "styles", "ibidnote.csl"), IBID_NOTE);
		writeFileSync(join(tmp, "settings.json"), JSON.stringify({ dbPath }));
		h = await HarnessHost.start({ db: dbPath, settings: join(tmp, "settings.json"), cache });
		await h.call("h.start");
		// Never let a modal MessageBox.Show block headless Word; tests that want keep:false override and reset.
		await h.call("h.answer", { keep: true });
		app = new App(h);
		const info = await app.init();
		void info;
		for (let i = 1; i <= 10; i++) picks.push((await app.pickFromKey(key(i)))!);
	}, 90_000);

	afterAll(async () => {
		await h?.stop();
		// Print route summary table so silent fallbacks are always visible.
		if (routeLog.length) {
			const pad = (s: string, n: number) => (s.length > n ? s.slice(0, n - 1) + "…" : s.padEnd(n));
			console.log("\n=== AddCitation Case Summary ===");
			console.log(`${pad("Case", 32)} ${pad("Route / fallback reason", 44)} ${pad("Result", 9)} Secs`);
			console.log("-".repeat(96));
			for (const r of routeLog) {
				const routeCol = r.route === "fast" ? "fast" : `${r.route}: ${r.reason || "unknown"}`;
				const resCol = r.result ?? "pass";
				const secCol = r.secs !== undefined ? r.secs.toFixed(1) : "-";
				console.log(`${pad(r.label || r.test, 32)} ${pad(routeCol, 44)} ${pad(resCol, 9)} ${secCol}`);
			}
			const counts = {
				fast: routeLog.filter((r) => r.route === "fast").length,
				fallback: routeLog.filter((r) => r.route === "fallback").length,
				skipped: routeLog.filter((r) => r.route === "skipped").length,
				error: routeLog.filter((r) => r.route === "error").length,
				pass: routeLog.filter((r) => r.result === "pass").length,
				fail: routeLog.filter((r) => r.result === "fail").length,
				waiting: routeLog.filter((r) => r.result === "waiting").length,
			};
			console.log(
				`Totals: fast=${counts.fast}, fallback=${counts.fallback}, skipped=${counts.skipped}, error=${counts.error} | pass=${counts.pass}, fail=${counts.fail}, waiting=${counts.waiting}\n`,
			);
		}
		try {
			if (tmp) rmSync(tmp, { recursive: true, force: true });
		} catch { }
	}, 60_000);

	// ============================================================ 0. doc.prepare

	test("0a. doc.prepare alone changes nothing (text, selection, saved flag, field count, undo)", async () => {
		setTest("0a doc.prepare no-op");
		const t0 = performance.now();
		const doc = await buildSimpleDoc("0a-prepare", "vancouver", [
			{ before: "Alpha ", items: [0], after: " beta " },
			{ before: "", items: [1], after: " end." },
		]);
		await h.call("h.open", { path: copyDoc(doc) });
		try {
			await moveCursorAfter("Alpha ");
			const stateBefore = await h.call<{ story: number; start: number; end: number; text: string; fields: number; saved: boolean }>("h.insertStoryState");
			const snapBefore = await snapshot();
			const res = await h.call<{ ok: boolean }>("doc.prepare", {});
			expect(res.ok).toBe(true);
			await Bun.sleep(400); // let background ThreadPool task finish
			const stateAfter = await h.call<{ story: number; start: number; end: number; text: string; fields: number; saved: boolean }>("h.insertStoryState");
			expect(stateAfter).toEqual(stateBefore);
			expect(stateAfter.saved).toBe(true);
			const snapAfter = await snapshot();
			expectRestored(snapBefore, snapAfter, "0a after doc.prepare");
			// Undo list must still be empty (h.undo returns ok:false when there is nothing to undo)
			const undoRes = await h.call<{ ok: boolean }>("h.undo", { times: 1 });
			expect(undoRes.ok).toBe(false);
			routeLog.push({ test: currentTestName, label: "0a doc.prepare no-op", route: "fast", reason: "", result: "pass", secs: (performance.now() - t0) / 1000 });
		} catch (e) {
			routeLog.push({ test: currentTestName, label: "0a doc.prepare no-op", route: "error", reason: String(e), result: "fail", secs: (performance.now() - t0) / 1000 });
			throw e;
		} finally {
			await h.call("h.close");
		}
	}, 120_000);

	// ============================================================ 1. Tracked changes

	test("1a. tracking on (Vancouver and APA): only user insertion tracked, zero JSON/format revisions", async () => {
		setTest("1a tracking on");
		const vanDoc = await buildSimpleDoc("1a-van", "vancouver", [
			{ before: "First ", items: [0], after: " middle " },
			{ before: "", items: [1], after: " end." },
		]);
		await verifyInsert({
			label: "van track-on",
			docPath: vanDoc,
			prepare: async () => {
				await h.call("h.track", { on: true, author: "Reviewer" });
				await moveCursorAfter("First ");
			},
			items: [picks[2]!],
			allowTrackInsert: true,
			checkAfter: (_b, a) => {
				expect(a.revisions.some((r) => r.type === "ins")).toBe(true);
				expect(a.revisions.every((r) => !/CSL_CITATION|ZOTERO_|citationID/.test(r.text))).toBe(true);
			},
		});

		const apaDoc = await buildSimpleDoc("1a-apa", "apa", [
			{ before: "First ", items: [0], after: " middle " },
			{ before: "", items: [1], after: " end." },
		]);
		await verifyInsert({
			label: "apa track-on",
			docPath: apaDoc,
			prepare: async () => {
				await h.call("h.track", { on: true, author: "Reviewer" });
				await moveCursorAfter("middle ");
			},
			items: [picks[2]!],
			allowTrackInsert: true,
		});
	}, 180_000);

	test("1b. tracking off with earlier insertions/deletions by other authors (Alice/Bob) preserved verbatim", async () => {
		setTest("1b earlier revs by Alice/Bob");
		const raw = await buildSimpleDoc("1b-raw", "vancouver", [
			{ before: "Alpha ", items: [0], after: " beta " },
			{ before: "", items: [1], after: " gamma." },
		]);
		const patched = join(tmp, "1b-other-authors.docx");
		patchDocx(raw, patched, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const betaRe = /<w:r\b[^>]*>(?:(?!<\/w:r>)[\s\S])*?<w:t\b[^>]*>([^<]*beta[^<]*)<\/w:t>(?:(?!<\/w:r>)[\s\S])*?<\/w:r>/;
			const betaM = betaRe.exec(doc);
			if (!betaM) throw new Error("beta run not found");
			const revXml =
				`<w:ins w:id="901" w:author="Alice" w:date="2026-01-10T10:00:00Z"><w:r><w:t xml:space="preserve">AliceNote </w:t></w:r></w:ins>` +
				`<w:del w:id="902" w:author="Bob" w:date="2026-01-11T10:00:00Z"><w:r><w:delText xml:space="preserve">BobOld </w:delText></w:r></w:del>` +
				betaM[0];
			doc = doc.slice(0, betaM.index) + revXml + doc.slice(betaM.index + betaM[0].length);
			zipSetText(zip, "word/document.xml", doc);
		});
		await verifyInsert({
			label: "other-author revs",
			docPath: patched,
			prepare: async () => {
				await h.call("h.track", { on: false });
				await moveCursorAfter("Alpha ");
			},
			items: [picks[2]!],
			checkAfter: (b, a) => {
				expect(b.revisions.some((r) => r.author === "Alice" && r.type === "ins" && r.text.includes("AliceNote"))).toBe(true);
				expect(b.revisions.some((r) => r.author === "Bob" && r.type === "del" && r.text.includes("BobOld"))).toBe(true);
				expect(a.revisions).toEqual(b.revisions);
			},
		});
	}, 120_000);

	test("1c. tracked deleted citation and tracked inserted citation", async () => {
		setTest("1c-1d tracked del/ins cite");
		const raw = await buildSimpleDoc("1c-raw", "vancouver", [
			{ before: "One ", items: [0], after: " two " },
			{ before: "", items: [1], after: " three " },
			{ before: "", items: [2], after: " end." },
		]);
		const delCite = join(tmp, "1c-del-cite.docx");
		patchDocx(raw, delCite, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const mid = findFieldSpan(doc, "item", 1);
			if (!mid) throw new Error("middle citation not found");
			const wrapped = `<w:del w:id="910" w:author="Reviewer" w:date="2026-01-12T10:00:00Z">${mid.xml
				.replace(/<w:instrText\b/g, "<w:delInstrText")
				.replace(/<\/w:instrText>/g, "</w:delInstrText>")
				.replace(/<w:t\b/g, "<w:delText")
				.replace(/<\/w:t>/g, "</w:delText>")}</w:del>`;
			doc = doc.slice(0, mid.start) + wrapped + doc.slice(mid.end);
			zipSetText(zip, "word/document.xml", doc);
		});
		await verifyInsert({
			label: "tracked deleted cite",
			docPath: delCite,
			prepare: async () => {
				await h.call("h.track", { on: false });
				await moveCursorAfter("One ");
			},
			items: [picks[3]!],
			checkAfter: (b, a) => {
				expect(b.revisions.some((r) => r.type === "del" && r.author === "Reviewer")).toBe(true);
				expect(a.revisions).toEqual(b.revisions);
			},
		});

		const insCite = join(tmp, "1d-ins-cite.docx");
		patchDocx(raw, insCite, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const mid = findFieldSpan(doc, "item", 1);
			if (!mid) throw new Error("middle citation not found");
			const wrapped = `<w:ins w:id="911" w:author="Reviewer" w:date="2026-01-12T10:00:00Z">${mid.xml}</w:ins>`;
			doc = doc.slice(0, mid.start) + wrapped + doc.slice(mid.end);
			zipSetText(zip, "word/document.xml", doc);
		});
		await verifyInsert({
			label: "tracked inserted cite",
			docPath: insCite,
			prepare: async () => {
				await h.call("h.track", { on: false });
				await moveCursorAfter("One ");
			},
			items: [picks[3]!],
			// The tracked-inserted citation stays a single suggestion with the same count, type, author and date,
			// only its visible number changes from "(2)" to "(3)". No w:del is added.
			expectedRevisions: (revs) => {
				let replaced = 0;
				const next = revs.map((r) => {
					if (r.type === "ins" && r.author === "Reviewer" && r.text === "(2)" && replaced === 0) {
						replaced++;
						return { ...r, text: "(3)" };
					}
					return r;
				});
				expect(replaced).toBe(1);
				return next;
			},
			checkAfter: (b, a) => {
				expect(b.revisions.some((r) => r.type === "ins" && r.author === "Reviewer" && r.text === "(2)")).toBe(true);
				expect(a.revisions.filter((r) => r.type === "del").length).toBe(0);
				const docXml = parseOpcParts(a.docXml).get("/word/document.xml") ?? a.docXml;
				const insMatches = [...docXml.matchAll(/<w:ins\b[^>]*>([\s\S]*?)<\/w:ins>/g)];
				expect(insMatches.length).toBe(1);
				expect(insMatches[0]![1]).toContain(key(2));
				expect(extractText(insMatches[0]![1]!).trim()).toBe("(3)");
			},
		});
	}, 180_000);

	test("1e. tracked change inside a citation's text and inside the reference list", async () => {
		setTest("1e tracked inside cite & bibl");
		const raw = await buildSimpleDoc("1e-raw", "vancouver", [
			{ before: "Alpha ", items: [0], after: " beta " },
			{ before: "", items: [1], after: " end." },
		]);
		const patched = join(tmp, "1e-inside-revs.docx");
		patchDocx(raw, patched, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const second = findFieldSpan(doc, "item", 1);
			if (!second) throw new Error("second citation not found");
			const modSecond = replaceFieldTextRun(
				second.xml,
				"(2)",
				`<w:del w:id="920" w:author="Ed" w:date="2026-01-12T10:00:00Z"><w:r><w:delText>(2)</w:delText></w:r></w:del>` +
					`<w:ins w:id="921" w:author="Ed" w:date="2026-01-12T10:00:00Z"><w:r><w:t>(2!)</w:t></w:r></w:ins>`,
			);
			doc = doc.slice(0, second.start) + modSecond + doc.slice(second.end);
			const bibl = findFieldSpan(doc, "bibl", 0);
			if (!bibl) throw new Error("bibliography not found");
			const modBibl = replaceFieldEnd(
				bibl.xml,
				`<w:ins w:id="922" w:author="Ed" w:date="2026-01-12T10:00:00Z"><w:r><w:t xml:space="preserve"> [note]</w:t></w:r></w:ins>`,
			);
			doc = doc.slice(0, bibl.start) + modBibl + doc.slice(bibl.end);
			zipSetText(zip, "word/document.xml", doc);
		});
		await verifyInsert({
			label: "rev inside cite+bibl",
			docPath: patched,
			prepare: async () => {
				await h.call("h.track", { on: false });
				await moveCursorAfter("Alpha ");
			},
			items: [picks[2]!],
			// Note: refreshing a doc with a revision inside bibl result may trigger bib rewrite (let parity + allowTrackInsert report clearly)
			allowTrackInsert: true,
			skipRefresh: false,
			checkAfter: (b, a) => {
				expect(b.revisions.some((r) => r.author === "Ed")).toBe(true);
				expect(a.revisions.every((r) => !/CSL_CITATION|ZOTERO_|citationID/.test(r.text))).toBe(true);
			},
		});
	}, 120_000);

	test("1f. tracking locked with a password refuses insert and leaves document untouched", async () => {
		setTest("1f tracking locked");
		const doc = await buildSimpleDoc("1f", "vancouver", [
			{ before: "Alpha ", items: [0], after: " end." },
		]);
		await verifyInsert({
			label: "locked tracking",
			docPath: doc,
			prepare: async () => {
				await h.call("h.lockTracking", { on: true, password: "secret" });
				await moveCursorAfter("Alpha ");
			},
			items: [picks[1]!],
			expectThrow: /Track Changes is locked/,
			skipParity: true,
			skipRefresh: true,
			skipUndo: true,
		});
	}, 120_000);

	// ============================================================ 2. Tables

	test("2a. standard 2x2 table: cursor in middle cell and last cell (Vancouver and APA)", async () => {
		setTest("2a standard table");
		const buildTable = async (style: "vancouver" | "apa") =>
			buildBaseDoc(`2a-${style}`, async () => {
				await app.setStyle(style, "en-US");
				await h.call("h.type", { text: "Before table " });
				await app.insertCitation([picks[0]!]);
				await h.call("h.table", { rows: 2, cols: 2 });
				await h.call("h.cell", { table: 1, row: 1, col: 1 });
				await h.call("h.type", { text: "R1C1 " });
				await app.insertCitation([picks[1]!]);
				await h.call("h.cell", { table: 1, row: 1, col: 2 });
				await h.call("h.type", { text: "R1C2 " });
				await h.call("h.cell", { table: 1, row: 2, col: 1 });
				await h.call("h.type", { text: "R2C1 " });
				await app.insertCitation([picks[2]!]);
				await h.call("h.cell", { table: 1, row: 2, col: 2 });
				await h.call("h.type", { text: "R2C2 " });
				await h.call("h.cursorEnd");
				await h.call("h.para");
				await h.call("h.type", { text: "After table " });
				await app.insertCitation([picks[3]!]);
				await h.call("h.para");
				await app.insertBibliography();
			});
		const vanTbl = await buildTable("vancouver");
		await verifyInsert({
			label: "van table R1C2",
			docPath: vanTbl,
			prepare: async () => {
				await h.call("h.cell", { table: 1, row: 1, col: 2 });
			},
			items: [picks[4]!],
			expectAllTexts: ["(1)", "(2)", "(3)", "(4)", "(5)"],
		});
		await verifyInsert({
			label: "van table last cell",
			docPath: vanTbl,
			prepare: async () => {
				await h.call("h.cell", { table: 1, row: 2, col: 2 });
			},
			items: [picks[4]!],
			expectAllTexts: ["(1)", "(2)", "(3)", "(4)", "(5)"],
		});

		const apaTbl = await buildTable("apa");
		await verifyInsert({
			label: "apa table R1C2",
			docPath: apaTbl,
			prepare: async () => {
				await h.call("h.cell", { table: 1, row: 1, col: 2 });
			},
			items: [picks[4]!],
		});
	}, 240_000);

	test("2b. complex tables: nested table, cell next to merged cell, and reference list inside a table", async () => {
		setTest("2b nested/merged/bibl-in-table");
		const raw = await buildBaseDoc("2b-raw", async () => {
			await app.setStyle("vancouver", "en-US");
			await h.call("h.type", { text: "Top " });
			await app.insertCitation([picks[0]!]);
			await h.call("h.table", { rows: 2, cols: 3 });
			await h.call("h.cell", { table: 1, row: 1, col: 1 });
			await h.call("h.type", { text: "M1 " });
			await app.insertCitation([picks[1]!]);
			await h.call("h.cell", { table: 1, row: 2, col: 2 });
			await h.call("h.type", { text: "TargetCell " });
			await h.call("h.cell", { table: 1, row: 2, col: 3 });
			await h.call("h.type", { text: "AfterCell " });
			await app.insertCitation([picks[2]!]);
			await h.call("h.cursorEnd");
			await h.call("h.para");
			await h.call("h.type", { text: "BiblTableMarker" });
		});

		const patched = join(tmp, "2b-complex-tables.docx");
		patchDocx(raw, patched, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			// Inject a horizontal merge (gridSpan=2) on row 1 cols 2+3 by merging the two empty trailing <w:tc> cells of row 1
			const tblM = /<w:tbl\b[^>]*>/.exec(doc);
			if (!tblM) throw new Error("table not found");
			const tblStart = tblM.index;
			const firstTrStart = doc.indexOf("<w:tr", tblStart);
			const firstTrEnd = doc.indexOf("</w:tr>", firstTrStart);
			let firstTr = doc.slice(firstTrStart, firstTrEnd);
			const tcs = [...firstTr.matchAll(/<w:tc\b[^>]*>[\s\S]*?<\/w:tc>/g)];
			if (tcs.length === 3) {
				const c2 = tcs[1]!;
				const c3 = tcs[2]!;
				const mergedC2 = /<w:tcPr\/>/.test(c2[0])
					? c2[0].replace("<w:tcPr/>", '<w:tcPr><w:gridSpan w:val="2"/></w:tcPr>')
					: c2[0].replace("<w:tcPr>", '<w:tcPr><w:gridSpan w:val="2"/>');
				firstTr = firstTr.slice(0, c2.index!) + mergedC2 + firstTr.slice(c3.index! + c3[0].length);
				doc = doc.slice(0, firstTrStart) + firstTr + doc.slice(firstTrEnd);
			}
			// Inject a nested table inside row 2 col 1 (just before its </w:tc>)
			const targetPos = doc.indexOf("TargetCell");
			const prevTcEnd = doc.lastIndexOf("</w:tc>", targetPos);
			const nestedCite = libraryItemCode("NEST0001", picks[4]!, "(3)");
			const nestedTbl =
				`<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/></w:tblPr><w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>` +
				`<w:tr><w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr>` +
				`<w:p><w:r><w:t xml:space="preserve">Nested </w:t></w:r>${fieldRunsXml(nestedCite, "(3)")}</w:p>` +
				`</w:tc></w:tr></w:tbl><w:p/>`;
			doc = doc.slice(0, prevTcEnd) + nestedTbl + doc.slice(prevTcEnd);

			// Replace BiblTableMarker paragraph with a table whose cell contains the ZOTERO_BIBL field
			const biblCode = buildBiblCode({ uncited: [], omitted: [], custom: [] });
			const biblTbl =
				`<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/></w:tblPr><w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>` +
				`<w:tr><w:tc><w:tcPr><w:tcW w:w="6000" w:type="dxa"/></w:tcPr>` +
				`<w:p>${fieldRunsXml(biblCode, "placeholder bibliography")}</w:p>` +
				`</w:tc></w:tr></w:tbl><w:p/>`;
			doc = doc.replace(/<w:p\b[^>]*>(?:(?!<\/w:p>)[\s\S])*?BiblTableMarker(?:(?!<\/w:p>)[\s\S])*?<\/w:p>/, biblTbl);
			zipSetText(zip, "word/document.xml", doc);
		});

		await verifyInsert({
			label: "nested+merged+biblTbl",
			docPath: patched,
			prepare: async () => {
				await moveCursorAfter("TargetCell ");
			},
			items: [picks[6]!],
			checkAfter: (b, a) => {
				// Nested table and bibliography table must remain intact
				expect(a.tables.length).toBe(b.tables.length);
				expect(a.tables[0]!.cells.some((c) => c.nestedTables >= 1)).toBe(true);
				expect(a.tables[0]!.cells.some((c) => c.gridSpan === 2)).toBe(true);
				expect(a.fields.some((f) => f.kind === "bibl")).toBe(true);
			},
		});
	}, 180_000);

	// ============================================================ 3. Footnotes and endnotes

	let doc3aCache: string | null = null;
	async function get3aDoc(): Promise<string> {
		if (doc3aCache) return doc3aCache;
		doc3aCache = await buildBaseDoc("3a-notes", async () => {
			await app.setStyle("vancouver", "en-US");
			await h.call("h.type", { text: "BodyStart " });
			await app.insertCitation([picks[0]!]);
			await h.call("h.type", { text: " mid " });
			await h.call("h.noteAdd", { story: "fn" });
			await h.call("h.noteSelect", { story: "fn", n: 1, at: "end" });
			await h.call("h.type", { text: "FnNote " });
			await app.insertCitation([picks[1]!]);
			await h.call("h.mainCursor", { start: 0 });
			await h.call("h.cursorEnd");
			await h.call("h.type", { text: " tail " });
			await h.call("h.noteAdd", { story: "en" });
			await h.call("h.noteSelect", { story: "en", n: 1, at: "end" });
			await h.call("h.type", { text: "EnNote " });
			await app.insertCitation([picks[2]!]);
			await h.call("h.mainCursor", { start: 0 });
			await h.call("h.cursorEnd");
			await h.call("h.para");
			await app.insertBibliography();
		});
		return doc3aCache;
	}

	test("3a-1. in-text style with citations in both a footnote and an endnote (cursor in body)", async () => {
		setTest("3a-1 body w/ fn+en cites");
		const doc = await get3aDoc();
		await verifyInsert({
			label: "3a-1 body w/ fn+en cites",
			docPath: doc,
			prepare: async () => {
				await moveCursorAfter("mid ");
			},
			items: [picks[3]!],
			checkAfter: (b, a) => {
				expect(a.footnotes).toBe(b.footnotes);
				expect(a.endnotes).toBe(b.endnotes);
				expect(a.fields.filter((f) => f.story === "fn").length).toBe(1);
				expect(a.fields.filter((f) => f.story === "en").length).toBe(1);
			},
		});
	}, 120_000);

	test("3a-2. in-text style with citations in both a footnote and an endnote (cursor inside fn)", async () => {
		setTest("3a-2 cursor inside fn");
		const doc = await get3aDoc();
		await verifyInsert({
			label: "3a-2 cursor inside fn",
			docPath: doc,
			prepare: async () => {
				await h.call("h.noteSelect", { story: "fn", n: 1, at: "end" });
				await h.call("h.type", { text: " " });
			},
			items: [picks[4]!],
			checkAfter: (_b, a) => {
				expect(a.fields.filter((f) => f.story === "fn").length).toBe(2);
			},
		});
	}, 120_000);

	test("3a-3. in-text style with citations in both a footnote and an endnote (cursor inside en)", async () => {
		setTest("3a-3 cursor inside en");
		const doc = await get3aDoc();
		await verifyInsert({
			label: "3a-3 cursor inside en",
			docPath: doc,
			prepare: async () => {
				await h.call("h.noteSelect", { story: "en", n: 1, at: "end" });
				await h.call("h.type", { text: " " });
			},
			items: [picks[5]!],
			checkAfter: (_b, a) => {
				expect(a.fields.filter((f) => f.story === "en").length).toBe(2);
			},
		});
	}, 120_000);

	test("3b. note style (ibidnote): new note + ibid. + subsequent", async () => {
		setTest("3b note style ibid");
		const doc = await buildBaseDoc("3b-ibid", async () => {
			await app.setStyle("ibidnote", "en-US");
			await h.call("h.type", { text: "Claim one" });
			await app.insertCitation([picks[0]!]);
			await h.call("h.cursorEnd");
			await h.call("h.type", { text: " claim two" });
		});

		await verifyInsert({
			label: "note style ibid",
			docPath: doc,
			prepare: async () => {
				await h.call("h.cursorEnd");
			},
			items: [picks[0]!],
			allowNewNote: true,
			checkAfter: (b, a) => {
				expect(a.footnotes).toBe(b.footnotes + 1);
				const fnTexts = a.fields.filter((f) => f.story === "fn").map((f) => f.text.toLowerCase());
				expect(fnTexts[1]).toContain("ibid");
			},
		});
	}, 120_000);

	// ============================================================ 4. Hand edits

	test("4a. hand-edited citation text: left alone when unchanged, asked (never silently overwritten) when renumbered", async () => {
		setTest("4a hand-edited cite");
		const apaDoc = await buildSimpleDoc("4a-apa", "apa", [
			{ before: "One ", items: [0], after: " two." },
		]);
		const apaEdited = join(tmp, "4a-apa-edited.docx");
		patchDocx(apaDoc, apaEdited, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const first = findFieldSpan(doc, "item", 0)!;
			const edited = replaceFieldTextRun(first.xml, "(Author1, 2001)", `<w:r><w:t>(Author1, 2001, hand)</w:t></w:r>`);
			doc = doc.slice(0, first.start) + edited + doc.slice(first.end);
			zipSetText(zip, "word/document.xml", doc);
		});
		await verifyInsert({
			label: "hand edit no change",
			docPath: apaEdited,
			answerKeep: true,
			prepare: async () => {
				await moveCursorAfter("two.");
			},
			items: [picks[1]!],
			skipRefresh: true,
			ignoreFieldCodeDiff: true,
			checkAfter: (_b, a, questions) => {
				// Must keep the hand-edited text (either left alone without asking, or asked and kept)
				const kept = a.fields.find((f) => f.kind === "item" && f.text.includes("hand"));
				expect(kept).toBeDefined();
				if (questions.length) console.log(`[4a no-change] asked: ${questions.join("; ")}`);
			},
		});

		const vanDoc = await buildSimpleDoc("4a-van", "vancouver", [
			{ before: "Start ", items: [0], after: " end." },
		]);
		const vanEdited = join(tmp, "4a-van-edited.docx");
		patchDocx(vanDoc, vanEdited, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const first = findFieldSpan(doc, "item", 0)!;
			const edited = replaceFieldTextRun(first.xml, "(1)", `<w:r><w:t>(1, hand)</w:t></w:r>`);
			doc = doc.slice(0, first.start) + edited + doc.slice(first.end);
			zipSetText(zip, "word/document.xml", doc);
		});
		await verifyInsert({
			label: "hand edit renum keep",
			docPath: vanEdited,
			answerKeep: true,
			prepare: async () => {
				await moveCursorAfter("Start");
			},
			items: [picks[1]!],
			skipRefresh: true,
			ignoreFieldCodeDiff: true,
			note: "check h.questions: fast route should ask via Ask(); old route defaults onModified=keep",
			checkAfter: (_b, a, questions) => {
				expect(a.fields.some((f) => f.kind === "item" && f.text.includes("hand"))).toBe(true);
				if (routeLog.at(-1)?.route === "fast") expect(questions.length).toBeGreaterThan(0);
			},
		});
		await verifyInsert({
			label: "hand edit renum overw",
			docPath: vanEdited,
			answerKeep: false,
			prepare: async () => {
				await moveCursorAfter("Start");
			},
			items: [picks[1]!],
			skipRefresh: true,
			skipParity: true, // old route defaults to keep, so answerKeep:false intentionally differs
			checkAfter: (_b, a, questions) => {
				if (routeLog.at(-1)?.route === "fast") {
					expect(questions.length).toBeGreaterThan(0);
					expect(a.fields.filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)", "(2)"]);
				}
			},
		});
	}, 240_000);

	let doc4bCache: string | null = null;
	async function get4bDoc(): Promise<string> {
		if (doc4bCache) return doc4bCache;
		doc4bCache = await buildSimpleDoc("4b", "vancouver", [
			{ before: "word", items: [0], after: "after " },
			{ before: "", items: [1], after: "tail." },
		]);
		return doc4bCache;
	}

	const itemKeysOf = (s: Snapshot) =>
		s.fields
			.filter((f) => f.parsed?.kind === "item")
			.map((f) => (f.parsed?.kind === "item" ? uriToKey(f.parsed.data.citationItems[0]?.uris?.[0] ?? "") : ""));

	test("4b-1. cursor directly before a citation (no whitespace): new citation lands BEFORE it on both routes", async () => {
		setTest("4b-1 tight before cite");
		const doc = await get4bDoc();
		await verifyInsert({
			label: "4b-1 tight before cite",
			docPath: doc,
			prepare: async () => {
				await moveCursorAfter("word");
			},
			items: [picks[2]!],
			expectAllTexts: ["(1)", "(2)", "(3)"],
			checkAfter: (_b, a) => {
				expect(itemKeysOf(a)).toEqual([key(3), key(1), key(2)]);
				const lines = (a.fields.find((f) => f.kind === "bibl")?.text ?? "").split("\r").filter((l) => l.trim());
				expect(lines[0]).toContain("Author3");
				expect(lines[1]).toContain("Author1");
				expect(lines[2]).toContain("Author2");
			},
		});
	}, 120_000);

	test("4b-2. cursor directly after a citation (no whitespace): new citation lands AFTER it on both routes", async () => {
		setTest("4b-2 tight after cite");
		const doc = await get4bDoc();
		await verifyInsert({
			label: "4b-2 tight after cite",
			docPath: doc,
			prepare: async () => {
				await moveCursorBefore("after ");
			},
			items: [picks[2]!],
			expectAllTexts: ["(1)", "(2)", "(3)"],
			checkAfter: (_b, a) => {
				expect(itemKeysOf(a)).toEqual([key(1), key(3), key(2)]);
				const lines = (a.fields.find((f) => f.kind === "bibl")?.text ?? "").split("\r").filter((l) => l.trim());
				expect(lines[0]).toContain("Author1");
				expect(lines[1]).toContain("Author3");
				expect(lines[2]).toContain("Author2");
			},
		});
	}, 120_000);

	// 4c: hand-edited reference list prompt (being built now).
	let doc4cVanRaw: string | null = null;
	let doc4cApaRaw: string | null = null;
	async function get4cVanRaw(): Promise<string> {
		if (doc4cVanRaw) return doc4cVanRaw;
		doc4cVanRaw = await buildSimpleDoc("4c-van-raw", "vancouver", [
			{ before: "One ", items: [0], after: " two " },
			{ before: "", items: [1], after: " end." },
		]);
		return doc4cVanRaw;
	}
	async function get4cApaRaw(): Promise<string> {
		if (doc4cApaRaw) return doc4cApaRaw;
		doc4cApaRaw = await buildSimpleDoc("4c-apa-raw", "apa", [
			{ before: "One ", items: [0], after: " two " },
			{ before: "", items: [1], after: " end." },
		]);
		return doc4cApaRaw;
	}

	async function runBiblPromptCase(opts: {
		label: string;
		docPath: string;
		answerKeep: boolean;
		expectAsked: number;
		checkBefore?: (bib: string) => void;
		checkKeep?: (bib: string) => void;
		checkNoAskOnSecond?: boolean;
		prepare?: () => Promise<void>;
	}): Promise<void> {
		const t0 = performance.now();
		await h.call("h.open", { path: copyDoc(opts.docPath) });
		let rec: RouteRecord = { test: currentTestName, label: opts.label, route: "skipped", reason: "not invoked", result: "waiting", secs: 0 };
		try {
			await h.call("h.answer", { keep: opts.answerKeep });
			if (opts.prepare) await opts.prepare();
			else await moveCursorAfter("One ");
			const bibBefore = (await app.readFields()).find((f) => f.kind === "bibl")?.text ?? "";
			opts.checkBefore?.(bibBefore);
			const q0 = (await questionsSeen()).length;
			const { host: h1, getRoute } = wrapHostForRoute(h, "normal");
			const a1 = new App(h1);
			await a1.init();
			await a1.insertCitation([picks[2]!]);
			rec = { ...getRoute(), label: opts.label, note: "4c bibl prompt", result: "waiting", secs: 0 };
			const q1 = (await questionsSeen()).slice(q0);
			const bib1 = (await app.readFields()).find((f) => f.kind === "bibl")?.text ?? "";
			expect({ label: opts.label, askedFirst: q1.length }).toEqual({ label: opts.label, askedFirst: opts.expectAsked });
			opts.checkKeep?.(bib1);
			if (opts.checkNoAskOnSecond) {
				const qMid = (await questionsSeen()).length;
				await moveCursorAfter("end.");
				await a1.insertCitation([picks[3]!]);
				const q2 = (await questionsSeen()).slice(qMid);
				expect({ label: opts.label, askedSecond: q2.length }).toEqual({ label: opts.label, askedSecond: 0 });
				const bib2 = (await app.readFields()).find((f) => f.kind === "bibl")?.text ?? "";
				opts.checkKeep?.(bib2);
			}
			rec.result = "pass";
		} catch (e) {
			rec.result = "fail";
			throw e;
		} finally {
			rec.secs = (performance.now() - t0) / 1000;
			routeLog.push(rec);
			try {
				await h.call("h.answer", { keep: true });
			} catch { }
			await h.call("h.close");
		}
	}

	test("4c-1. hand-edited bibliography (added word), keep: asked once, list stays, later insert does not ask", async () => {
		setTest("4c-1 bibl +word keep");
		const raw = await get4cVanRaw();
		const path = join(tmp, "4c-added-word.docx");
		patchDocx(raw, path, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const bibl = findFieldSpan(doc, "bibl", 0)!;
			const mod = bibl.xml.replace("Author1", "Author1 HANDWORD");
			if (mod === bibl.xml) throw new Error("4c-1 patch did not match Author1 in bibliography");
			doc = doc.slice(0, bibl.start) + mod + doc.slice(bibl.end);
			zipSetText(zip, "word/document.xml", doc);
		});
		await runBiblPromptCase({
			label: "4c-1 [WAIT] bibl +word keep",
			docPath: path,
			answerKeep: true,
			expectAsked: 1,
			checkBefore: (bib) => expect(bib).toContain("HANDWORD"),
			checkKeep: (bib) => expect(bib).toContain("HANDWORD"),
			checkNoAskOnSecond: true,
		});
	}, 120_000);

	test("4c-2. hand-edited bibliography (added word), replace: asked once, new list written", async () => {
		setTest("4c-2 bibl +word replace");
		const raw = await get4cVanRaw();
		const path = join(tmp, "4c-added-word-rep.docx");
		patchDocx(raw, path, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const bibl = findFieldSpan(doc, "bibl", 0)!;
			const mod = bibl.xml.replace("Author1", "Author1 HANDWORD");
			if (mod === bibl.xml) throw new Error("4c-2 patch did not match Author1 in bibliography");
			doc = doc.slice(0, bibl.start) + mod + doc.slice(bibl.end);
			zipSetText(zip, "word/document.xml", doc);
		});
		await runBiblPromptCase({
			label: "4c-2 [WAIT] bibl +word repl",
			docPath: path,
			answerKeep: false,
			expectAsked: 1,
			checkBefore: (bib) => expect(bib).toContain("HANDWORD"),
			checkKeep: (bib) => {
				expect(bib).not.toContain("HANDWORD");
				expect(bib).toContain("Author3");
			},
		});
	}, 120_000);

	test("4c-3. hand-edited bibliography (deleted entry), keep: asked once, entry stays deleted, later insert does not ask", async () => {
		setTest("4c-3 bibl -entry keep");
		const raw = await get4cVanRaw();
		const path = join(tmp, "4c-deleted-entry.docx");
		patchDocx(raw, path, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const bibl = findFieldSpan(doc, "bibl", 0)!;
			// findFieldSpan stops at the field-end run inside the last entry's <w:p>, so bibl.xml has no closing </w:p> for Author2.
			// Drop from the </w:p> before Author2 through the run right before fldCharType="end", keeping entry 1's <w:p> open around end.
			const endM = /<w:r\b[^>]*>(?:(?!<\/w:r>)[\s\S])*?fldCharType="end"[\s\S]*?<\/w:r>$/.exec(bibl.xml);
			if (!endM) throw new Error("4c-3 bibliography end run not found");
			const author2Idx = bibl.xml.indexOf("Author2");
			if (author2Idx < 0 || author2Idx >= endM.index) throw new Error("4c-3 Author2 not found in bibliography");
			const prevParaClose = bibl.xml.lastIndexOf("</w:p>", author2Idx);
			if (prevParaClose < 0) throw new Error("4c-3 paragraph break before Author2 not found");
			const mod = bibl.xml.slice(0, prevParaClose) + bibl.xml.slice(endM.index);
			if (mod.includes("Author2")) throw new Error("4c-3 Author2 was not removed");
			doc = doc.slice(0, bibl.start) + mod + doc.slice(bibl.end);
			zipSetText(zip, "word/document.xml", doc);
		});
		await runBiblPromptCase({
			label: "4c-3 [WAIT] bibl -entry keep",
			docPath: path,
			answerKeep: true,
			expectAsked: 1,
			checkBefore: (bib) => {
				expect(bib).toContain("Author1");
				expect(bib).not.toContain("Author2");
			},
			checkKeep: (bib) => expect(bib).not.toContain("Author2"),
			checkNoAskOnSecond: true,
		});
	}, 120_000);

	test("4c-4. hand-edited bibliography (own paragraph added), keep: asked once, paragraph stays, later insert does not ask", async () => {
		setTest("4c-4 bibl +para keep");
		const raw = await get4cVanRaw();
		const path = join(tmp, "4c-own-para.docx");
		patchDocx(raw, path, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const bibl = findFieldSpan(doc, "bibl", 0)!;
			const mod = replaceFieldEnd(bibl.xml, `</w:p><w:p><w:r><w:t>My own custom paragraph</w:t></w:r></w:p><w:p>`);
			if (!mod.includes("My own custom paragraph")) throw new Error("4c-4 custom paragraph was not inserted");
			doc = doc.slice(0, bibl.start) + mod + doc.slice(bibl.end);
			zipSetText(zip, "word/document.xml", doc);
		});
		await runBiblPromptCase({
			label: "4c-4 [WAIT] bibl +para keep",
			docPath: path,
			answerKeep: true,
			expectAsked: 1,
			checkBefore: (bib) => expect(bib).toContain("My own custom paragraph"),
			checkKeep: (bib) => expect(bib).toContain("My own custom paragraph"),
			checkNoAskOnSecond: true,
		});
	}, 120_000);

	test("4c-5. reviewer tracked insertion inside bibliography also triggers the question", async () => {
		setTest("4c-5 bibl tracked ins");
		const raw = await get4cVanRaw();
		const path = join(tmp, "4c-tracked-ins.docx");
		patchDocx(raw, path, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const bibl = findFieldSpan(doc, "bibl", 0)!;
			const mod = replaceFieldEnd(
				bibl.xml,
				`<w:ins w:id="940" w:author="Reviewer" w:date="2026-01-12T10:00:00Z"><w:r><w:t xml:space="preserve"> [review]</w:t></w:r></w:ins>`,
			);
			doc = doc.slice(0, bibl.start) + mod + doc.slice(bibl.end);
			zipSetText(zip, "word/document.xml", doc);
		});
		await runBiblPromptCase({
			label: "4c-5 [WAIT] bibl tracked ins",
			docPath: path,
			answerKeep: true,
			expectAsked: 1,
			checkBefore: (bib) => expect(bib).toContain("[review]"),
			checkKeep: (bib) => expect(bib).toContain("[review]"),
		});
	}, 120_000);

	test("4c-6. untouched Vancouver bibliography (tabs): never asks", async () => {
		setTest("4c-6 untouched VAN bibl");
		const raw = await get4cVanRaw();
		await runBiblPromptCase({
			label: "4c-6 untouched VAN bibl",
			docPath: raw,
			answerKeep: true,
			expectAsked: 0,
			checkNoAskOnSecond: true,
		});
	}, 120_000);

	test("4c-7. untouched APA bibliography: never asks", async () => {
		setTest("4c-7 untouched APA bibl");
		const raw = await get4cApaRaw();
		await runBiblPromptCase({
			label: "4c-7 untouched APA bibl",
			docPath: raw,
			answerKeep: true,
			expectAsked: 0,
			checkNoAskOnSecond: true,
		});
	}, 120_000);

	test("4c-8. untouched Vancouver bibliography after closing and reopening: never asks", async () => {
		setTest("4c-8 reopen VAN bibl");
		const t0 = performance.now();
		const raw = await get4cVanRaw();
		const copy = copyDoc(raw);
		await h.call("h.open", { path: copy });
		await moveCursorAfter("One ");
		const q0 = (await questionsSeen()).length;
		const { host: h1, getRoute } = wrapHostForRoute(h, "normal");
		const a1 = new App(h1);
		await a1.init();
		await a1.insertCitation([picks[2]!]);
		await h.call("h.saveAs", { path: copy });
		await h.call("h.close");
		// Reopen the saved document and insert again: still must never ask
		await h.call("h.open", { path: copy });
		let rec: RouteRecord = { ...getRoute(), label: "4c-8 reopen VAN bibl", result: "waiting", secs: 0 };
		try {
			await moveCursorAfter("end.");
			const { host: h2 } = wrapHostForRoute(h, "normal");
			const a2 = new App(h2);
			await a2.init();
			await a2.insertCitation([picks[3]!]);
			const asked = (await questionsSeen()).slice(q0);
			expect({ label: "4c-8 reopen VAN bibl", asked: asked.length }).toEqual({ label: "4c-8 reopen VAN bibl", asked: 0 });
			rec.result = "pass";
		} catch (e) {
			rec.result = "fail";
			throw e;
		} finally {
			rec.secs = (performance.now() - t0) / 1000;
			routeLog.push(rec);
			await h.call("h.close");
		}
	}, 120_000);

	// ============================================================ 5. Moving things

	test("5a. cut-and-pasted citation, copied citation (duplicate citationID), and dragged paragraph", async () => {
		setTest("5a move/dup/drag");
		const raw = await buildSimpleDoc("5a-raw", "vancouver", [
			{ before: "ParaA ", items: [0], after: "" },
		]);
		await h.call("h.open", { path: raw });
		await h.call("h.cursorEnd");
		await h.call("h.para");
		await h.call("h.type", { text: "ParaB " });
		await app.insertCitation([picks[1]!]);
		await h.call("h.para");
		await h.call("h.type", { text: "ParaC " });
		await app.insertCitation([picks[2]!]);
		await h.call("h.para");
		await app.insertBibliography();
		const fullRaw = join(tmp, "5a-full.docx");
		await h.call("h.saveAs", { path: fullRaw });
		await h.call("h.close");

		const mutated = join(tmp, "5a-mutated.docx");
		patchDocx(fullRaw, mutated, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const pRe = /<w:p\b[^>]*>[\s\S]*?<\/w:p>/g;
			const paras = [...doc.matchAll(pRe)];
			const pA = paras.find((m) => m[0].includes("ParaA"));
			const pB = paras.find((m) => m[0].includes("ParaB"));
			const pC = paras.find((m) => m[0].includes("ParaC"));
			if (!pA || !pB || !pC) throw new Error("expected ParaA/ParaB/ParaC");
			// Duplicate ParaA's citation field (same citationID!) into ParaC
			const citeA = findFieldSpan(pA[0], "item", 0)!;
			const pCWithDup = pC[0].replace("</w:p>", ` ${citeA.xml}</w:p>`);
			// Simulate dragged paragraph: swap order to ParaB, ParaA, ParaC(with dup of A)
			const firstIdx = Math.min(pA.index!, pB.index!, pC.index!);
			const lastEnd = Math.max(pA.index! + pA[0].length, pB.index! + pB[0].length, pC.index! + pC[0].length);
			doc = doc.slice(0, firstIdx) + pB[0] + pA[0] + pCWithDup + doc.slice(lastEnd);
			zipSetText(zip, "word/document.xml", doc);
		});

		await verifyInsert({
			label: "moved+dupID+drag",
			docPath: mutated,
			prepare: async () => {
				await moveCursorAfter("ParaA ");
			},
			items: [picks[3]!],
			note: "duplicate citationID + reordered paragraphs",
			checkAfter: (b, a) => {
				expect(b.fields.filter((f) => f.kind === "item").length).toBe(4);
				expect(a.fields.filter((f) => f.kind === "item").length).toBe(5);
			},
		});
	}, 180_000);

	test("5b. undo between two citations (harness lacks h.redo — see Phase 1 notes)", async () => {
		setTest("5b undo between cites");
		const doc = await buildSimpleDoc("5b", "vancouver", [
			{ before: "One ", items: [0], after: " two " },
			{ before: "", items: [1], after: " end." },
		]);
		await h.call("h.open", { path: copyDoc(doc) });
		try {
			await moveCursorAfter("One ");
			const before = await snapshot();
			const { host: h1, getRoute: r1 } = wrapHostForRoute(h, "normal");
			const a1 = new App(h1);
			await a1.init();
			await a1.insertCitation([picks[2]!]);
			routeLog.push({ ...r1(), label: "5b insert C1" });
			const mid = await snapshot();
			await h.call("h.cursorEnd");
			await h.call("h.type", { text: " extra " });
			const afterType = await snapshot();
			const { host: h2, getRoute: r2 } = wrapHostForRoute(h, "normal");
			const a2 = new App(h2);
			await a2.init();
			await a2.insertCitation([picks[3]!]);
			routeLog.push({ ...r2(), label: "5b insert C2" });
			await h.call("h.undo", { times: 1 });
			expectRestored(afterType, await snapshot(), "5b undo C2");
			await h.call("h.undo", { times: 1 }); // undo " extra "
			expectRestored(mid, await snapshot(), "5b undo typing");
			await h.call("h.undo", { times: 1 }); // undo C1
			expectRestored(before, await snapshot(), "5b undo C1");
		} finally {
			await h.call("h.close");
		}
	}, 120_000);

	// ============================================================ 6. Other Word parts

	test("6a. citations in a text box and a header stay intact and are not counted", async () => {
		setTest("6a textbox + header cite");
		const raw = await buildBaseDoc("6a-raw", async () => {
			await app.setStyle("vancouver", "en-US");
			await h.call("h.type", { text: "Body " });
			await app.insertCitation([picks[0]!]);
			await h.call("h.type", { text: " end." });
			await h.call("h.para");
			await app.insertBibliography();
			await h.call("h.unsupportedInsertStory", { story: "frame" });
		});
		const patched = join(tmp, "6a-hdr-txbx.docx");
		patchDocx(raw, patched, (zip) => {
			const hdrCite = libraryItemCode("HDR00001", picks[6]!, "(H)");
			const hdrXml =
				`<?xml version="1.0" encoding="UTF-8" standalone="yes"?>` +
				`<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">` +
				`<w:p><w:r><w:t xml:space="preserve">Header </w:t></w:r>${fieldRunsXml(hdrCite, "(H)")}</w:p></w:hdr>`;
			zipSetText(zip, "word/header1.xml", hdrXml);
			ensureContentTypeOverride(zip, "/word/header1.xml", "application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml");
			const relId = ensureDocumentRel(
				zip,
				"rIdZnHdr1",
				"http://schemas.openxmlformats.org/officeDocument/2006/relationships/header",
				"header1.xml",
			);
			let doc = zipGetText(zip, "word/document.xml")!;
			doc = doc.replace(/<w:sectPr\b([^>]*)>/, `<w:sectPr$1><w:headerReference w:type="default" r:id="${relId}"/>`);
			const tbCite = libraryItemCode("TBX00001", picks[5]!, "(T)");
			doc = doc.replace(
				/(<w:txbxContent\b[^>]*>[\s\S]*?<w:t[^>]*>)(Text box)(<\/w:t>[\s\S]*?<\/w:txbxContent>)/g,
				`$1Text box </w:t></w:r>${fieldRunsXml(tbCite, "(T)")}<w:r><w:t>$3`,
			);
			zipSetText(zip, "word/document.xml", doc);
		});

		await verifyInsert({
			label: "hdr+txbx intact",
			docPath: patched,
			prepare: async () => {
				await moveCursorAfter("Body ");
			},
			items: [picks[1]!],
			checkAfter: (b, a) => {
				// Neither header nor textbox citation should be counted in main readFields() or bibliography
				expect(b.fields.filter((f) => f.kind === "item").length).toBe(1);
				expect(a.fields.filter((f) => f.kind === "item").length).toBe(2);
				const bib = a.fields.find((f) => f.kind === "bibl")?.text ?? "";
				expect(bib).not.toContain("Author7");
				expect(bib).not.toContain("Author6");
				expect(a.textboxes.map(stripRsids)).toEqual(b.textboxes.map(stripRsids));
				if (b.hasParts.headers) expect(normPartMap(a.headers)).toEqual(normPartMap(b.headers));
			},
		});
	}, 180_000);

	test("6b. content controls (w:sdt), comments anchored on a citation, and bookmarks", async () => {
		setTest("6b sdt+comments+bookmarks");
		const raw = await buildSimpleDoc("6b-raw", "vancouver", [
			{ before: "Before ", items: [0], after: " middle " },
			{ before: "", items: [1], after: " end." },
		]);
		const patched = join(tmp, "6b-sdt-cmt-bm.docx");
		patchDocx(raw, patched, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			// Wrap the 1st citation in a comment anchor + bookmark
			const first = findFieldSpan(doc, "item", 0)!;
			const wrappedFirst =
				`<w:bookmarkStart w:id="71" w:name="CiteOneBm"/>` +
				`<w:commentRangeStart w:id="50"/>${first.xml}<w:commentRangeEnd w:id="50"/>` +
				`<w:r><w:commentReference w:id="50"/></w:r>` +
				`<w:bookmarkEnd w:id="71"/>`;
			doc = doc.slice(0, first.start) + wrappedFirst + doc.slice(first.end);
			// Wrap the 2nd citation in an inline content control (w:sdt)
			const second = findFieldSpan(doc, "item", 1)!;
			const wrappedSecond =
				`<w:sdt><w:sdtPr><w:tag w:val="zinc-cc-cite"/><w:id w:val="555001"/></w:sdtPr>` +
				`<w:sdtContent>${second.xml}</w:sdtContent></w:sdt>`;
			doc = doc.slice(0, second.start) + wrappedSecond + doc.slice(second.end);
			zipSetText(zip, "word/document.xml", doc);

			const commentsXml =
				`<?xml version="1.0" encoding="UTF-8" standalone="yes"?>` +
				`<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">` +
				`<w:comment w:id="50" w:author="Reviewer" w:date="2026-01-12T10:00:00Z">` +
				`<w:p><w:r><w:t>Verify this citation</w:t></w:r></w:p></w:comment></w:comments>`;
			zipSetText(zip, "word/comments.xml", commentsXml);
			ensureContentTypeOverride(zip, "/word/comments.xml", "application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml");
			ensureDocumentRel(
				zip,
				"rIdZnCmt1",
				"http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments",
				"comments.xml",
			);
		});

		await verifyInsert({
			label: "sdt+cmt+bm",
			docPath: patched,
			prepare: async () => {
				await moveCursorAfter("middle ");
			},
			items: [picks[2]!],
			checkAfter: (b, a) => {
				expect(b.contentControls).toBeGreaterThanOrEqual(1);
				expect(b.bookmarks.some((bm) => bm.name === "CiteOneBm")).toBe(true);
				if (b.hasParts.comments) expect(b.comments.some((c) => c.text.includes("Verify this citation"))).toBe(true);
				expect(a.contentControls).toBe(b.contentControls);
				expect(a.commentAnchors).toEqual(b.commentAnchors);
			},
		});
	}, 180_000);

	test("6c. cross-reference (REF), TOC, and nested field", async () => {
		setTest("6c REF + TOC + nested");
		const raw = await buildSimpleDoc("6c-raw", "vancouver", [
			{ before: "Intro ", items: [0], after: " body " },
			{ before: "", items: [1], after: " end." },
		]);
		const patched = join(tmp, "6c-nested.docx");
		patchDocx(raw, patched, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const nestedPara =
				`<w:p><w:bookmarkStart w:id="77" w:name="SecOne"/><w:r><w:t>Section One</w:t></w:r><w:bookmarkEnd w:id="77"/>` +
				`<w:r><w:t xml:space="preserve"> see </w:t></w:r>${fieldRunsXml("REF SecOne \\h", "Section One")}` +
				`<w:r><w:t xml:space="preserve"> </w:t></w:r>` +
				`<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> QUOTE "Page </w:instrText></w:r>` +
				`<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r>` +
				`<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>` +
				`<w:r><w:instrText xml:space="preserve">" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r>` +
				`<w:r><w:t>Page 1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>` +
				`<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \\o "1-3" </w:instrText></w:r>` +
				`<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Heading </w:t></w:r>` +
				`<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF SecOne </w:instrText></w:r>` +
				`<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>` +
				`<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>`;
			doc = doc.replace("<w:body>", `<w:body>${nestedPara}`);
			zipSetText(zip, "word/document.xml", doc);
		});

		await verifyInsert({
			label: "REF+TOC+nested",
			docPath: patched,
			prepare: async () => {
				await moveCursorAfter("Intro ");
			},
			items: [picks[2]!],
			checkAfter: (b, a) => {
				expect(a.fieldCount).toBe(b.fieldCount + 1);
				expect(a.bookmarks.some((bm) => bm.name === "SecOne")).toBe(true);
			},
		});
	}, 180_000);

	test("6d. hidden text, columns, section break, RTL, OMML equation, and tab-aligned numbered list", async () => {
		setTest("6d layout+rtl+eq+numlist");
		const raw = await buildSimpleDoc("6d-raw", "vancouver", [
			{ before: "Alpha ", items: [0], after: " beta " },
			{ before: "", items: [1], after: " end." },
		]);
		const patched = join(tmp, "6d-layout.docx");
		patchDocx(raw, patched, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const rich =
				`<w:p><w:r><w:rPr><w:vanish/></w:rPr><w:t>HiddenSecret</w:t></w:r></w:p>` +
				`<w:p><w:pPr><w:bidi/></w:pPr><w:r><w:rPr><w:rtl/></w:rPr><w:t xml:space="preserve">نص تجريبي </w:t></w:r></w:p>` +
				`<w:p><m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">` +
				`<m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f></m:oMath></w:p>` +
				`<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="99"/></w:numPr></w:pPr><w:r><w:t>List item one</w:t></w:r></w:p>` +
				`<w:p><w:pPr><w:sectPr><w:type w:val="nextPage"/><w:cols w:num="2" w:space="720"/></w:sectPr></w:pPr></w:p>`;
			doc = insertBeforeSectPr(doc, rich);
			doc = doc.replace(/<w:sectPr\b([^>]*)>/, `<w:sectPr$1><w:cols w:num="2" w:space="720"/>`);
			zipSetText(zip, "word/document.xml", doc);

			// Add/extend word/numbering.xml with a tab-aligned decimal list style (id=99)
			const abs =
				`<w:abstractNum w:abstractNumId="99"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/>` +
				`<w:suff w:val="tab"/><w:lvlText w:val="%1."/><w:lvlJc w:val="left"/>` +
				`<w:pPr><w:tabs><w:tab w:val="num" w:pos="720"/></w:tabs><w:ind w:left="720" w:hanging="360"/></w:pPr>` +
				`</w:lvl></w:abstractNum>`;
			const num = `<w:num w:numId="99"><w:abstractNumId w:val="99"/></w:num>`;
			const existingNum = zipGetText(zip, "word/numbering.xml");
			if (existingNum) {
				const firstNum = existingNum.indexOf("<w:num ");
				const merged =
					firstNum >= 0
						? existingNum.slice(0, firstNum) + abs + existingNum.slice(firstNum).replace("</w:numbering>", num + "</w:numbering>")
						: existingNum.replace("</w:numbering>", abs + num + "</w:numbering>");
				zipSetText(zip, "word/numbering.xml", merged);
			} else {
				const newNum =
					`<?xml version="1.0" encoding="UTF-8" standalone="yes"?>` +
					`<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">${abs}${num}</w:numbering>`;
				zipSetText(zip, "word/numbering.xml", newNum);
				ensureContentTypeOverride(
					zip,
					"/word/numbering.xml",
					"application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml",
				);
				ensureDocumentRel(
					zip,
					"rIdZnNum1",
					"http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering",
					"numbering.xml",
				);
			}
		});

		await verifyInsert({
			label: "vanish+rtl+eq+cols+list",
			docPath: patched,
			prepare: async () => {
				await moveCursorAfter("Alpha ");
			},
			items: [picks[2]!],
			checkAfter: (b, a) => {
				expect(b.hiddenRuns.some((t) => t.includes("HiddenSecret"))).toBe(true);
				expect(b.rtlParas).toBeGreaterThanOrEqual(1);
				expect(b.equations).toBeGreaterThanOrEqual(1);
				expect(b.sectionCount).toBeGreaterThanOrEqual(2);
				expect(a.hiddenRuns).toEqual(b.hiddenRuns);
				expect(a.equations).toEqual(b.equations);
				expect(a.sectionCount).toEqual(b.sectionCount);
			},
		});
	}, 180_000);

	// ============================================================ 7. Reference list positions

	let doc7aEmpty: string | null = null;
	let doc7aNoBibl: string | null = null;
	let doc7aWithBibl: string | null = null;
	async function get7aEmpty(): Promise<string> {
		if (doc7aEmpty) return doc7aEmpty;
		doc7aEmpty = await buildBaseDoc("7a-empty-prefs", async () => {
			await app.setStyle("vancouver", "en-US");
			await h.call("h.type", { text: "Solo " });
		});
		return doc7aEmpty;
	}
	async function get7aNoBibl(): Promise<string> {
		if (doc7aNoBibl) return doc7aNoBibl;
		doc7aNoBibl = await buildSimpleDoc(
			"7a-no-bibl",
			"vancouver",
			[
				{ before: "A ", items: [0], after: " B " },
				{ before: "", items: [1], after: " C " },
				{ before: "", items: [2], after: " end." },
			],
			false,
		);
		return doc7aNoBibl;
	}
	async function get7aWithBibl(): Promise<string> {
		if (doc7aWithBibl) return doc7aWithBibl;
		doc7aWithBibl = await buildSimpleDoc("7a-with-bibl", "vancouver", [
			{ before: "A ", items: [0], after: " B " },
			{ before: "", items: [1], after: " C " },
			{ before: "", items: [2], after: " end." },
		]);
		return doc7aWithBibl;
	}

	test("7a-1. reference list: only entry (no list yet)", async () => {
		setTest("7a-1 only entry no bibl");
		await verifyInsert({
			label: "7a-1 only entry no bibl",
			docPath: await get7aEmpty(),
			prepare: async () => {
				await moveCursorAfter("Solo ");
			},
			items: [picks[0]!],
			expectAllTexts: ["(1)"],
		});
	}, 120_000);

	test("7a-2. reference list: first entry with no list in document", async () => {
		setTest("7a-2 first w/ no bibl");
		await verifyInsert({
			label: "7a-2 first w/ no bibl",
			docPath: await get7aNoBibl(),
			prepare: async () => {
				await moveCursorBefore("A ");
			},
			items: [picks[3]!],
			expectAllTexts: ["(1)", "(2)", "(3)", "(4)"],
		});
	}, 120_000);

	test("7a-3. reference list: insert as first entry", async () => {
		setTest("7a-3 bibl first entry");
		await verifyInsert({
			label: "7a-3 bibl first entry",
			docPath: await get7aWithBibl(),
			prepare: async () => {
				await moveCursorBefore("A ");
			},
			items: [picks[3]!],
			expectAllTexts: ["(1)", "(2)", "(3)", "(4)"],
			checkAfter: (_b, a) => {
				const bib = a.fields.find((f) => f.kind === "bibl")?.text ?? "";
				expect(bib.split("\r").filter((l) => l.trim()).length).toBe(4);
			},
		});
	}, 120_000);

	test("7a-4. reference list: insert as middle entry", async () => {
		setTest("7a-4 bibl middle entry");
		await verifyInsert({
			label: "7a-4 bibl middle entry",
			docPath: await get7aWithBibl(),
			prepare: async () => {
				await moveCursorAfter("B ");
			},
			items: [picks[3]!],
			expectAllTexts: ["(1)", "(2)", "(3)", "(4)"],
		});
	}, 120_000);

	test("7a-5. reference list: insert as last entry", async () => {
		setTest("7a-5 bibl last entry");
		await verifyInsert({
			label: "7a-5 bibl last entry",
			docPath: await get7aWithBibl(),
			prepare: async () => {
				await moveCursorAfter("end.");
			},
			items: [picks[3]!],
			expectAllTexts: ["(1)", "(2)", "(3)", "(4)"],
		});
	}, 120_000);

	let doc7bMid: string | null = null;
	let doc7bTwo: string | null = null;
	async function get7bMid(): Promise<string> {
		if (doc7bMid) return doc7bMid;
		doc7bMid = await buildBaseDoc("7b-mid-bibl", async () => {
			await app.setStyle("vancouver", "en-US");
			await h.call("h.type", { text: "Before " });
			await app.insertCitation([picks[0]!]);
			await h.call("h.para");
			await app.insertBibliography();
			await h.call("h.cursorEnd");
			await h.call("h.para");
			await h.call("h.type", { text: "AfterBibl " });
			await app.insertCitation([picks[1]!]);
		});
		return doc7bMid;
	}
	async function get7bTwo(): Promise<string> {
		if (doc7bTwo) return doc7bTwo;
		const midBibl = await get7bMid();
		const twoBibls = join(tmp, "7b-two-bibls.docx");
		patchDocx(midBibl, twoBibls, (zip) => {
			let doc = zipGetText(zip, "word/document.xml")!;
			const bibl = findFieldSpan(doc, "bibl", 0)!;
			doc = insertBeforeSectPr(doc, `<w:p>${bibl.xml}</w:p>`);
			zipSetText(zip, "word/document.xml", doc);
		});
		doc7bTwo = twoBibls;
		return doc7bTwo;
	}

	test("7b-1. reference list not at end of document", async () => {
		setTest("7b-1 bibl not at end");
		await verifyInsert({
			label: "7b-1 bibl not at end",
			docPath: await get7bMid(),
			prepare: async () => {
				await moveCursorAfter("Before ");
			},
			items: [picks[2]!],
			expectAllTexts: ["(1)", "(2)", "(3)"],
		});
	}, 120_000);

	test("7b-2. two reference lists in one document", async () => {
		setTest("7b-2 two reference lists");
		await verifyInsert({
			label: "7b-2 two reference lists",
			docPath: await get7bTwo(),
			prepare: async () => {
				await moveCursorAfter("Before ");
			},
			items: [picks[2]!],
			checkAfter: (_b, a) => {
				const bibls = a.fields.filter((f) => f.kind === "bibl");
				expect(bibls.length).toBe(2);
				for (const b of bibls) expect(b.text.split("\r").filter((l) => l.trim()).length).toBe(3);
			},
		});
	}, 120_000);

	// ============================================================ 8. Document changes between read and write

	test("8a. document changes between sidebar read and doc.addCitation (typing, tracking turned on)", async () => {
		setTest("8a stale before addCitation");
		const doc = await buildSimpleDoc("8a", "vancouver", [
			{ before: "Alpha ", items: [0], after: " beta " },
			{ before: "", items: [1], after: " end." },
		]);
		await verifyInsert({
			label: "typed before call",
			docPath: doc,
			prepare: async () => {
				await moveCursorAfter("Alpha ");
			},
			items: [picks[2]!],
			onBeforeAddCitation: async () => {
				await h.call("h.type", { text: "INSERTED " });
			},
			allowFieldFmtChange: true, // we intentionally typed "INSERTED " before the call
			skipParity: true, // live mutation intentionally differs from baseline
			skipUndo: true, // typing itself adds an undo record
			checkAfter: (_b, a) => {
				expect(a.bodyText).toContain("INSERTED ");
				expect(a.fields.filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)", "(2)", "(3)"]);
			},
		});

		await verifyInsert({
			label: "track on before call",
			docPath: doc,
			prepare: async () => {
				await moveCursorAfter("Alpha ");
			},
			items: [picks[2]!],
			allowTrackInsert: true,
			allowTrackToggle: true,
			onBeforeAddCitation: async () => {
				await h.call("h.track", { on: true, author: "Late" });
			},
			skipParity: true,
			skipUndo: true,
			checkAfter: (_b, a) => {
				expect(a.trackOn).toBe(true);
				expect(a.revisions.every((r) => !/CSL_CITATION|ZOTERO_|citationID/.test(r.text))).toBe(true);
			},
		});
	}, 180_000);

	test("8b. older route detects change between read and doc.begin", async () => {
		setTest("8b stale old route doc.begin");
		const doc = await buildSimpleDoc("8b", "vancouver", [
			{ before: "Alpha ", items: [0], after: " beta " },
			{ before: "", items: [1], after: " end." },
		]);
		await h.call("h.open", { path: copyDoc(doc) });
		try {
			await moveCursorAfter("Alpha ");
			const realCall = h.call.bind(h);
			let reads = 0;
			let injected = false;
			const staleHost = Object.create(h) as HarnessHost;
			staleHost.call = async <T = any>(method: string, params: Record<string, unknown> = {}): Promise<T> => {
				if (method === "doc.addCitation") throw new Error("unknown method doc.addCitation");
				if (method === "doc.fields") reads++;
				if (method === "doc.begin" && !injected) {
					injected = true;
					await realCall("h.type", { text: "LATE " });
				}
				return realCall<T>(method, params);
			};
			const staleApp = new App(staleHost);
			await staleApp.init();
			await staleApp.insertCitation([picks[2]!]);
			expect(reads).toBe(2); // re-read after detecting the stale signature
			expect((await h.call<{ text: string }>("h.text")).text).toContain("LATE ");
			expect((await app.readFields()).filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)", "(2)", "(3)"]);
		} finally {
			await h.call("h.close");
		}
	}, 120_000);

	// ============================================================ 9. Vancouver vs APA & middle renumbering

	test("8c. h.meanwhile: document changed between field read and writes inside doc.addCitation", async () => {
		setTest("8c h.meanwhile inside addCitation");
		const doc = await buildSimpleDoc("8c-meanwhile", "vancouver", [
			{ before: "Alpha ", items: [0], after: " beta " },
			{ before: "", items: [1], after: " gamma " },
			{ before: "", items: [2], after: " end." },
		]);
		const cases: {
			label: string;
			actions: (before: Snapshot) => { method: string; params: Record<string, unknown> }[];
			/** If ok:true is allowed (e.g. harmless typing before target), check document integrity. */
			allowOk?: (before: Snapshot, after: Snapshot) => void;
		}[] = [
			{
				label: "8c type before target",
				actions: () => [
					{ method: "h.cursor", params: { start: 0 } },
					{ method: "h.type", params: { text: "MEANWHILE " } },
				],
				allowOk: (b, a) => {
					expect(a.fields.filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)", "(2)", "(3)", "(4)"]);
					expect(a.fields.filter((f) => f.kind === "item").length).toBe(b.fields.filter((f) => f.kind === "item").length + 1);
				},
			},
			{
				label: "8c delete citation",
				actions: (b) => {
					const second = b.fields.filter((f) => f.kind === "item")[1]!;
					const cid = second.parsed?.kind === "item" ? second.parsed.data.citationID : "";
					return [{ method: "doc.delete", params: { ref: { story: "main", idx: second.idx, kind: "item", cid } } }];
				},
			},
			{
				label: "8c edit citation text",
				actions: (b) => {
					const second = b.fields.filter((f) => f.kind === "item")[1]!;
					const cid = second.parsed?.kind === "item" ? second.parsed.data.citationID : "";
					return [{ method: "doc.set", params: { ref: { story: "main", idx: second.idx, kind: "item", cid }, runs: [{ t: "MID_EDIT" }] } }];
				},
			},
			{
				label: "8c insert field earlier",
				actions: () => [
					{ method: "h.cursor", params: { start: 0 } },
					{ method: "h.plainField", params: { code: "PAGE" } },
				],
			},
			{
				label: "8c tracking switched on",
				actions: () => [{ method: "h.track", params: { on: true, author: "MidAuthor" } }],
				allowOk: (_b, a) => {
					expect(a.trackOn).toBe(true);
					expect(a.revisions.every((r) => !/CSL_CITATION|ZOTERO_|citationID/.test(r.text))).toBe(true);
					expect(a.fields.filter((f) => f.kind === "item").map((f) => f.text)).toEqual(["(1)", "(2)", "(3)", "(4)"]);
				},
			},
		];

		for (const tc of cases) {
			const t0 = performance.now();
			let rec: RouteRecord = { test: currentTestName, label: tc.label, route: "error", reason: "did not run", result: "fail", secs: 0 };
			await h.call("h.open", { path: copyDoc(doc) });
			try {
				await moveCursorAfter("Alpha ");
				const before = await snapshot();
				await h.call("h.meanwhile", { actions: tc.actions(before) });
				const r = await h.call<{ ok: boolean; reason?: string }>("doc.addCitation", {
					name: "Zinc: Insert citation",
					citation: { items: [{ key: picks[3]!.key }] },
				});
				const after = await snapshot();
				if (!r.ok) {
					rec = { test: currentTestName, label: tc.label, route: "fallback", reason: r.reason ?? "ok:false", result: "fail", secs: 0 };
					// Document must be completely unchanged when AddCitation reports ok:false (undoing even meanwhile actions in its undo step)
					expectRestored(before, after, `${tc.label} (ok:false rollback)`);
					rec.result = "pass";
				} else {
					rec = { test: currentTestName, label: tc.label, route: "fast", reason: "accepted after meanwhile", result: "fail", secs: 0 };
					if (!tc.allowOk) {
						throw new Error(`${tc.label}: expected ok:false rollback, got ok:true`);
					}
					tc.allowOk(before, after);
					rec.result = "pass";
				}
			} catch (e) {
				if (rec.result !== "pass") rec.reason = rec.reason || (e instanceof Error ? e.message : String(e));
				throw e;
			} finally {
				rec.secs = (performance.now() - t0) / 1000;
				routeLog.push(rec);
				try {
					await h.call("h.meanwhile", { actions: [] });
				} catch { }
				await h.call("h.close");
			}
		}
	}, 240_000);

	let doc9aVan: string | null = null;
	let doc9aApa: string | null = null;
	async function get9aVanDoc(): Promise<string> {
		if (doc9aVan) return doc9aVan;
		doc9aVan = await buildSimpleDoc("9a-van", "vancouver", [
			{ before: "C1 ", items: [0], after: " C2 " },
			{ before: "", items: [1], after: " C3 " },
			{ before: "", items: [2], after: " C4 " },
			{ before: "", items: [3], after: " C5 " },
			{ before: "", items: [4], after: " end." },
		]);
		return doc9aVan;
	}
	async function get9aApaDoc(): Promise<string> {
		if (doc9aApa) return doc9aApa;
		doc9aApa = await buildSimpleDoc("9a-apa", "apa", [
			{ before: "C1 ", items: [0], after: " C2 " },
			{ before: "", items: [8], after: " C3 " },
			{ before: "", items: [1], after: " end." },
		]);
		return doc9aApa;
	}

	test("9a-1. middle citation renumbers later ones in Vancouver (no prepare)", async () => {
		setTest("9a-1 van middle renumber");
		await verifyInsert({
			label: "9a-1 van middle renumber",
			docPath: await get9aVanDoc(),
			prepare: async () => {
				await moveCursorAfter("C2 ");
			},
			items: [picks[5]!],
			expectAllTexts: ["(1)", "(2)", "(3)", "(4)", "(5)", "(6)"],
			checkAfter: (_b, a) => {
				const bib = a.fields.find((f) => f.kind === "bibl")?.text ?? "";
				const lines = bib.split("\r").filter((l) => l.trim());
				expect(lines.length).toBe(6);
				const idx6 = lines.findIndex((l) => l.includes("Author6"));
				const idx2 = lines.findIndex((l) => l.includes("Author2"));
				expect(idx6).toBeGreaterThanOrEqual(0);
				expect(idx2).toBeGreaterThan(idx6);
			},
		});
	}, 120_000);

	test("9a-2. middle citation renumbers later ones in Vancouver (with doc.prepare)", async () => {
		setTest("9a-2 van middle w/ prepare");
		await verifyInsert({
			label: "9a-2 van middle w/ prepare",
			docPath: await get9aVanDoc(),
			withPrepare: true,
			prepare: async () => {
				await moveCursorAfter("C2 ");
			},
			items: [picks[5]!],
			expectAllTexts: ["(1)", "(2)", "(3)", "(4)", "(5)", "(6)"],
		});
	}, 120_000);

	test("9a-3. middle citation updates APA order/disambiguation (no prepare)", async () => {
		setTest("9a-3 apa middle disambig");
		await verifyInsert({
			label: "9a-3 apa middle disambig",
			docPath: await get9aApaDoc(),
			prepare: async () => {
				await moveCursorAfter("C2 ");
			},
			items: [picks[9]!],
			checkAfter: (_b, a) => {
				const t = a.fields.filter((f) => f.kind === "item").map((f) => f.text);
				expect(t.some((s) => s.includes("2020a"))).toBe(true);
				expect(t.some((s) => s.includes("2020b"))).toBe(true);
				expect(uriToKey(picks[9]!.uris[0]!)).toBe(key(10));
			},
		});
	}, 120_000);

	test("9a-4. middle citation updates APA order/disambiguation (with doc.prepare)", async () => {
		setTest("9a-4 apa middle w/ prepare");
		await verifyInsert({
			label: "9a-4 apa middle w/ prepare",
			docPath: await get9aApaDoc(),
			withPrepare: true,
			prepare: async () => {
				await moveCursorAfter("C2 ");
			},
			items: [picks[9]!],
			checkAfter: (_b, a) => {
				const t = a.fields.filter((f) => f.kind === "item").map((f) => f.text);
				expect(t.some((s) => s.includes("2020a"))).toBe(true);
				expect(t.some((s) => s.includes("2020b"))).toBe(true);
			},
		});
	}, 120_000);
});
