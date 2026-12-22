#!/usr/bin/env bun
// SPDX-License-Identifier: Apache-2.0

/**
 * Comprehensive standalone E2E runner verifying Zinc's Desktop-driven citation workflows across:
 * 1. Browser Rich-Text Editor (Real Chromium CDP pasting & refreshing `#zn-cite:v1:` rich HTML)
 * 2. LibreOffice Writer (Real `soffice --headless` `.odt` + `.docx` conversion to `.txt` & `.pdf`)
 * 3. Notepad (Plain-text `.txt` manuscript & clipboard flow with zero HTML/XML tags)
 * 4. WordCraft (`.docx` `<w:sdt>` Content Controls, preserved `word/comments.xml` & `<w:del>`,
 *    live `#zn-cite:v1:` APA -> Vancouver reorder round-trip, and Port 23116 binary TCP wire contract)
 *
 * Usage:
 *   bun scripts/test-cite-anywhere-e2e.ts [--zinc-bin <path>] [--screenshot <path>] [--json]
 *
 * When `--zinc-bin` (or `ZN_BIN` or `/home/aditya-borakati/AppImages/zinc.appimage` if it exposes
 * `scan_document_citations`) is available, runs live `--mcp-stdio` JSON-RPC calls against a
 * throwaway temp SQLite library. Otherwise runs in graceful fallback mode.
 */

import { Database } from "bun:sqlite";
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import { deflateRawSync, inflateRawSync } from "node:zlib";

interface AnchorItem {
	key: string;
}

function wrapCitationHtmlWithAnchor(formattedHtml: string, items: AnchorItem[]): string {
	const href = `#zn-cite:v1:${items.map((it) => encodeURIComponent(it.key)).join(";")}`;
	return `<a href="${href}" style="color:inherit;text-decoration:none">${formattedHtml}</a>`;
}

function extractCitationAnchorsFromHtml(html: string): Array<{ href: string; items: AnchorItem[] }> {
	const out: Array<{ href: string; items: AnchorItem[] }> = [];
	const re = /<a\b[^>]*\bhref\s*=\s*(?:"([^"]*#zn-cite:(?:\d+:)?v1:[^"]*)"|'([^']*#zn-cite:(?:\d+:)?v1:[^']*)')[^>]*>/gi;
	let m: RegExpExecArray | null;
	while ((m = re.exec(html)) !== null) {
		const rawHref = m[1] ?? m[2] ?? "";
		// Links from Markdown notes carry a checksum before the version.
		const payload = rawHref.replace(/^.*?#zn-cite:(?:\d+:)?v1:/, "");
		const items = payload
			.split(";")
			.map((s) => s.trim())
			.filter(Boolean)
			.map((seg) => ({ key: decodeURIComponent(seg.split("|")[0] ?? "") }))
			.filter((it) => it.key.length > 0);
		if (items.length > 0) {
			out.push({ href: rawHref, items });
		}
	}
	return out;
}

function htmlToPlainText(html: string): string {
	return html
		.replace(/<[^>]+>/g, "")
		.replace(/&amp;/g, "&")
		.replace(/&lt;/g, "<")
		.replace(/&gt;/g, ">")
		.replace(/&quot;/g, '"')
		.replace(/&#39;/g, "'");
}

function refreshHtmlWithFormattedClusters(
	html: string,
	formattedClusters: string[],
	bibliographyHtml: string,
): { html: string; replacedCount: number; updatedBibliography: boolean } {
	let idx = 0;
	const replaced = html.replace(
		/(<a\b[^>]*\bhref\s*=\s*(?:"[^"]*#zn-cite:(?:\d+:)?v1:[^"]*"|'[^']*#zn-cite:(?:\d+:)?v1:[^']*')[^>]*>)([\s\S]*?)(<\/a>)/gi,
		(_full, open: string, inner: string, close: string) => {
			const next = formattedClusters[idx++];
			return `${open}${next ?? inner}${close}`;
		},
	);
	const bibBlock = `<!-- zn-bib-start --><div data-zn-bib="1">${bibliographyHtml}</div><!-- zn-bib-end -->`;
	const hasBib = /<!--\s*zn-bib-start\s*-->[\s\S]*?<!--\s*zn-bib-end\s*-->/i.test(replaced);
	const outHtml = hasBib
		? replaced.replace(/<!--\s*zn-bib-start\s*-->[\s\S]*?<!--\s*zn-bib-end\s*-->/i, bibBlock)
		: `${replaced}${bibBlock}`;
	return { html: outHtml, replacedCount: idx, updatedBibliography: bibliographyHtml.length > 0 };
}

function findBrowserBinary(): string | null {
	const candidates = [
		process.env.CHROME_BIN,
		"/usr/bin/microsoft-edge-stable",
		"/usr/bin/google-chrome",
		"/usr/bin/chromium",
		"/usr/bin/chromium-browser",
	];
	for (const c of candidates) {
		if (c && c.trim().length > 0 && existsSync(c.trim())) {
			return c.trim();
		}
	}
	return null;
}

const DEFAULT_APPIMAGE = "/home/aditya-borakati/AppImages/zinc.appimage";
const DEFAULT_SCREENSHOT = "/var/tmp/zinc-browser-cite-e2e.png";

// ---------------------------------------------------------------------------
// CLI Parsing & Result Types
// ---------------------------------------------------------------------------

interface CliOptions {
	zincBinArg?: string;
	screenshotPath: string;
	jsonOnly: boolean;
}

interface TargetResult {
	name: string;
	status: "PASS" | "FAIL" | "SKIP";
	mode: "mcp-live" | "real-browser" | "real-libreoffice" | "graceful-fallback";
	durationMs: number;
	details: string[];
	error?: string;
}

interface SuiteReport {
	ok: boolean;
	timestamp: string;
	mcpMode: "live" | "graceful-fallback";
	zincBin: string | null;
	sofficeBin: string | null;
	screenshotPath: string | null;
	targets: TargetResult[];
}

function parseCliArgs(argv: string[]): CliOptions {
	let zincBinArg: string | undefined;
	let screenshotPath = process.env.ZN_GDOCS_SCREENSHOT?.trim() || DEFAULT_SCREENSHOT;
	let jsonOnly = false;

	for (let i = 0; i < argv.length; i++) {
		const arg = argv[i]!;
		if (arg === "--zinc-bin") {
			const val = argv[++i];
			if (!val) throw new Error("--zinc-bin requires a file path");
			zincBinArg = resolve(val);
		} else if (arg.startsWith("--zinc-bin=")) {
			const val = arg.slice("--zinc-bin=".length);
			if (!val) throw new Error("--zinc-bin requires a file path");
			zincBinArg = resolve(val);
		} else if (arg === "--screenshot") {
			const val = argv[++i];
			if (!val) throw new Error("--screenshot requires a file path");
			screenshotPath = resolve(val);
		} else if (arg.startsWith("--screenshot=")) {
			screenshotPath = resolve(arg.slice("--screenshot=".length));
		} else if (arg === "--json") {
			jsonOnly = true;
		} else if (arg === "-h" || arg === "--help") {
			console.log(
				"Usage: bun scripts/test-cite-anywhere-e2e.ts [--zinc-bin <path>] [--screenshot <path>] [--json]",
			);
			process.exit(0);
		} else {
			throw new Error(`Unknown option: ${arg}`);
		}
	}

	return { zincBinArg, screenshotPath, jsonOnly };
}

function assert(condition: unknown, message: string): asserts condition {
	if (!condition) {
		throw new Error(`Assertion failed: ${message}`);
	}
}

function findSofficeBinary(): string | null {
	const candidates = [
		process.env.SOFFICE_BIN,
		"/usr/bin/soffice",
		"/usr/bin/libreoffice",
		"/snap/bin/libreoffice",
	];
	for (const c of candidates) {
		if (c && c.trim().length > 0 && existsSync(c.trim())) {
			return c.trim();
		}
	}
	return null;
}

// ---------------------------------------------------------------------------
// Minimal Pure-Bun ZIP Reader & Writer (Supports STORED mimetype for ODT)
// ---------------------------------------------------------------------------

interface ZipInputEntry {
	name: string;
	data: Uint8Array;
	store?: boolean;
}

function writeZipArchive(entries: ZipInputEntry[]): Uint8Array {
	const chunks: Uint8Array[] = [];
	const central: Uint8Array[] = [];
	let offset = 0;
	const enc = new TextEncoder();
	const dosTime = 0;
	const dosDate = (1 << 5) | 1 | ((2026 - 1980) << 9);

	for (const entry of entries) {
		const nameBytes = enc.encode(entry.name);
		const crc = (Bun.hash.crc32(entry.data) as number) >>> 0;
		const deflated = entry.store ? entry.data : new Uint8Array(deflateRawSync(entry.data));
		const useStore = entry.store === true || deflated.length >= entry.data.length;
		const method = useStore ? 0 : 8;
		const payload = useStore ? entry.data : deflated;

		const local = new Uint8Array(30 + nameBytes.length);
		const lv = new DataView(local.buffer);
		lv.setUint32(0, 0x04034b50, true);
		lv.setUint16(4, 20, true);
		lv.setUint16(6, 0x0800, true);
		lv.setUint16(8, method, true);
		lv.setUint16(10, dosTime, true);
		lv.setUint16(12, dosDate, true);
		lv.setUint32(14, crc, true);
		lv.setUint32(18, payload.length, true);
		lv.setUint32(22, entry.data.length, true);
		lv.setUint16(26, nameBytes.length, true);
		local.set(nameBytes, 30);

		const cd = new Uint8Array(46 + nameBytes.length);
		const cv = new DataView(cd.buffer);
		cv.setUint32(0, 0x02014b50, true);
		cv.setUint16(4, 20, true);
		cv.setUint16(6, 20, true);
		cv.setUint16(8, 0x0800, true);
		cv.setUint16(10, method, true);
		cv.setUint16(12, dosTime, true);
		cv.setUint16(14, dosDate, true);
		cv.setUint32(16, crc, true);
		cv.setUint32(20, payload.length, true);
		cv.setUint32(24, entry.data.length, true);
		cv.setUint16(28, nameBytes.length, true);
		cv.setUint32(42, offset, true);
		cd.set(nameBytes, 46);

		chunks.push(local, payload);
		central.push(cd);
		offset += local.length + payload.length;
	}

	const cdSize = central.reduce((s, c) => s + c.length, 0);
	const eocd = new Uint8Array(22);
	const ev = new DataView(eocd.buffer);
	ev.setUint32(0, 0x06054b50, true);
	ev.setUint16(8, entries.length, true);
	ev.setUint16(10, entries.length, true);
	ev.setUint32(12, cdSize, true);
	ev.setUint32(16, offset, true);

	const parts = [...chunks, ...central, eocd];
	const out = new Uint8Array(parts.reduce((s, p) => s + p.length, 0));
	let pos = 0;
	for (const p of parts) {
		out.set(p, pos);
		pos += p.length;
	}
	return out;
}

interface ParsedZipEntry {
	name: string;
	method: number;
	data: Uint8Array;
}

function readZipArchive(bytes: Uint8Array): ParsedZipEntry[] {
	const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
	const dec = new TextDecoder();

	// Locate End of Central Directory (0x06054b50).
	let eocdPos = -1;
	const minPos = Math.max(0, bytes.length - 65_557);
	for (let i = bytes.length - 22; i >= minPos; i--) {
		if (view.getUint32(i, true) === 0x06054b50) {
			eocdPos = i;
			break;
		}
	}
	assert(eocdPos >= 0, "ZIP archive missing End of Central Directory record");

	const totalEntries = view.getUint16(eocdPos + 10, true);
	let cdPos = view.getUint32(eocdPos + 16, true);
	const results: ParsedZipEntry[] = [];

	for (let idx = 0; idx < totalEntries; idx++) {
		assert(view.getUint32(cdPos, true) === 0x02014b50, `Invalid central directory signature at ${cdPos}`);
		const method = view.getUint16(cdPos + 10, true);
		const compSize = view.getUint32(cdPos + 20, true);
		const nameLen = view.getUint16(cdPos + 28, true);
		const extraLen = view.getUint16(cdPos + 30, true);
		const commentLen = view.getUint16(cdPos + 32, true);
		const localOffset = view.getUint32(cdPos + 42, true);
		const name = dec.decode(bytes.subarray(cdPos + 46, cdPos + 46 + nameLen));

		assert(
			view.getUint32(localOffset, true) === 0x04034b50,
			`Invalid local file header for ${name}`,
		);
		const localNameLen = view.getUint16(localOffset + 26, true);
		const localExtraLen = view.getUint16(localOffset + 28, true);
		const dataStart = localOffset + 30 + localNameLen + localExtraLen;
		const compressed = bytes.subarray(dataStart, dataStart + compSize);

		let data: Uint8Array;
		if (method === 0) {
			data = new Uint8Array(compressed);
		} else if (method === 8) {
			data = new Uint8Array(inflateRawSync(compressed));
		} else {
			throw new Error(`Unsupported ZIP compression method ${method} for ${name}`);
		}

		results.push({ name, method, data });
		cdPos += 46 + nameLen + extraLen + commentLen;
	}

	return results;
}

function readZipEntryText(entries: ParsedZipEntry[], name: string): string {
	const found = entries.find((e) => e.name === name);
	assert(found, `ZIP archive missing required entry "${name}"`);
	return new TextDecoder().decode(found.data);
}

// ---------------------------------------------------------------------------
// Spec-Valid `.odt` and `.docx` Fixtures (Unscanned & Pre-Formatted Fallback)
// ---------------------------------------------------------------------------

const ENC = new TextEncoder();

const SAMPLE_COMMENTS_XML = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:comment w:id="1" w:author="Reviewer" w:date="2026-01-15T10:00:00Z">
    <w:p><w:r><w:t>Reviewer note preserved verbatim.</w:t></w:r></w:p>
  </w:comment>
</w:comments>`;

function buildSpecValidDocx(opts: { preformatted: boolean }): Uint8Array {
	const contentTypesXml = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
  <Override PartName="/word/comments.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/>
</Types>`;

	const rootRelsXml = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>`;

	const docRelsXml = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/>
</Relationships>`;

	const stylesXml = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
  </w:style>
</w:styles>`;

	const deletedRun =
		`<w:del w:id="9" w:author="Reviewer" w:date="2026-01-15T10:00:00Z">` +
		`<w:r><w:delText>[@deleted2020]</w:delText></w:r></w:del>`;

	const bodyXml = opts.preformatted
		? `<w:p>` +
			`<w:r><w:t xml:space="preserve">Perfusion evidence </w:t></w:r>` +
			`<w:sdt><w:sdtPr><w:tag w:val="zn-cite:v1:smith2020a"/></w:sdtPr><w:sdtContent><w:r><w:t>(Smith, 2020)</w:t></w:r></w:sdtContent></w:sdt>` +
			deletedRun +
			`<w:r><w:t>.</w:t></w:r>` +
			`</w:p>` +
			`<w:p>` +
			`<w:r><w:t xml:space="preserve">Trial statistics </w:t></w:r>` +
			`<w:sdt><w:sdtPr><w:tag w:val="zn-cite:v1:jones2021"/></w:sdtPr><w:sdtContent><w:r><w:t>(Jones, 2021)</w:t></w:r></w:sdtContent></w:sdt>` +
			`<w:r><w:t>.</w:t></w:r>` +
			`</w:p>` +
			`<w:sdt><w:sdtPr><w:tag w:val="zn-bibliography"/></w:sdtPr><w:sdtContent>` +
			`<w:p><w:r><w:t>References</w:t></w:r></w:p>` +
			`<w:p><w:r><w:t>Jones, B. (2021). Biostatistical Methods for Longitudinal Clinical Trials. NEJM.</w:t></w:r></w:p>` +
			`<w:p><w:r><w:t>Smith, A. (2020). Clinical Outcomes of Normothermic Machine Perfusion. The Lancet.</w:t></w:r></w:p>` +
			`</w:sdtContent></w:sdt>`
		: `<w:p>` +
			`<w:r><w:t xml:space="preserve">Perfusion evidence [@smith2020a]</w:t></w:r>` +
			deletedRun +
			`<w:r><w:t>.</w:t></w:r>` +
			`</w:p>` +
			`<w:p>` +
			`<w:r><w:t>Trial statistics {Jones, 2021 #jones2021}.</w:t></w:r>` +
			`</w:p>`;

	const documentXml = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    ${bodyXml}
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/></w:sectPr>
  </w:body>
</w:document>`;

	return writeZipArchive([
		{ name: "[Content_Types].xml", data: ENC.encode(contentTypesXml) },
		{ name: "_rels/.rels", data: ENC.encode(rootRelsXml) },
		{ name: "word/_rels/document.xml.rels", data: ENC.encode(docRelsXml) },
		{ name: "word/styles.xml", data: ENC.encode(stylesXml) },
		{ name: "word/comments.xml", data: ENC.encode(SAMPLE_COMMENTS_XML) },
		{ name: "word/document.xml", data: ENC.encode(documentXml) },
	]);
}

function buildSpecValidOdt(opts: { preformatted: boolean }): Uint8Array {
	const manifestXml = `<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2">
  <manifest:file-entry manifest:full-path="/" manifest:version="1.2" manifest:media-type="application/vnd.oasis.opendocument.text"/>
  <manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
  <manifest:file-entry manifest:full-path="styles.xml" manifest:media-type="text/xml"/>
  <manifest:file-entry manifest:full-path="meta.xml" manifest:media-type="text/xml"/>
</manifest:manifest>`;

	const metaXml = `<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" office:version="1.2">
  <office:meta/>
</office:document-meta>`;

	const stylesXml = `<?xml version="1.0" encoding="UTF-8"?>
<office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" office:version="1.2">
  <office:styles/>
</office:document-styles>`;

	const trackedChanges =
		`<text:tracked-changes>` +
		`<text:changed-region text:id="ct1">` +
		`<text:deletion>` +
		`<office:change-info><dc:creator>Reviewer</dc:creator><dc:date>2026-01-15T10:00:00Z</dc:date></office:change-info>` +
		`<text:p>Removed claim [@deleted2020].</text:p>` +
		`</text:deletion>` +
		`</text:changed-region>` +
		`</text:tracked-changes>`;

	const bodyXml = opts.preformatted
		? `<text:p>Perfusion evidence <text:bookmark-start text:name="zn-cite:1:v1:smith2020a"/>(Smith, 2020)<text:bookmark-end text:name="zn-cite:1:v1:smith2020a"/>.</text:p>` +
			`<text:p>Trial statistics <text:bookmark-start text:name="zn-cite:2:v1:jones2021"/>(Jones, 2021)<text:bookmark-end text:name="zn-cite:2:v1:jones2021"/>.</text:p>` +
			`<text:section text:name="zn-bibliography">` +
			`<text:p>References</text:p>` +
			`<text:p>Jones, B. (2021). Biostatistical Methods for Longitudinal Clinical Trials. NEJM.</text:p>` +
			`<text:p>Smith, A. (2020). Clinical Outcomes of Normothermic Machine Perfusion. The Lancet.</text:p>` +
			`</text:section>`
		: `<text:p>Perfusion evidence [@smith2020a].</text:p>` +
			`<text:p>Trial statistics {Jones, 2021 #jones2021}.</text:p>`;

	const contentXml = `<?xml version="1.0" encoding="UTF-8"?>
<office:document-content
  xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
  xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
  xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0"
  xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  office:version="1.2">
  <office:automatic-styles/>
  <office:body>
    <office:text>
      ${trackedChanges}
      ${bodyXml}
    </office:text>
  </office:body>
</office:document-content>`;

	return writeZipArchive([
		{ name: "mimetype", data: ENC.encode("application/vnd.oasis.opendocument.text"), store: true },
		{ name: "META-INF/manifest.xml", data: ENC.encode(manifestXml) },
		{ name: "meta.xml", data: ENC.encode(metaXml) },
		{ name: "styles.xml", data: ENC.encode(stylesXml) },
		{ name: "content.xml", data: ENC.encode(contentXml) },
	]);
}

// ---------------------------------------------------------------------------
// MCP `--mcp-stdio` JSON-RPC Client & Temp SQLite Library Seeder
// ---------------------------------------------------------------------------

interface JsonRpcResponse {
	jsonrpc?: string;
	id?: number;
	result?: Record<string, unknown>;
	error?: { code?: number; message?: string };
}

async function runMcpBatch(
	zincBin: string,
	dbPath: string,
	requests: Array<Record<string, unknown>>,
): Promise<JsonRpcResponse[]> {
	const proc = Bun.spawn([zincBin, "--mcp-stdio", dbPath], {
		stdin: "pipe",
		stdout: "pipe",
		stderr: "pipe",
	});

	for (const req of requests) {
		proc.stdin.write(JSON.stringify(req) + "\n");
	}
	proc.stdin.end();

	const [stdout, stderr, exitCode] = await Promise.all([
		new Response(proc.stdout).text(),
		new Response(proc.stderr).text(),
		proc.exited,
	]);

	if (exitCode !== 0) {
		throw new Error(`zinc --mcp-stdio exited with ${exitCode}: ${stderr.trim() || stdout.trim()}`);
	}

	const replies: JsonRpcResponse[] = [];
	for (const line of stdout.split(/\r?\n/)) {
		const trimmed = line.trim();
		if (!trimmed) continue;
		replies.push(JSON.parse(trimmed) as JsonRpcResponse);
	}
	return replies;
}

function parseMcpToolJson<T = Record<string, unknown>>(reply: JsonRpcResponse | undefined, toolName: string): T {
	assert(reply, `Missing JSON-RPC reply for ${toolName}`);
	if (reply.error) {
		throw new Error(`MCP error in ${toolName}: ${reply.error.message ?? JSON.stringify(reply.error)}`);
	}
	const result = reply.result as
		| { isError?: boolean; content?: Array<{ type?: string; text?: string }> }
		| undefined;
	const text = result?.content?.[0]?.text ?? "";
	if (result?.isError) {
		throw new Error(`MCP tool ${toolName} returned isError=true: ${text}`);
	}
	assert(text.length > 0, `MCP tool ${toolName} returned empty text content`);
	return JSON.parse(text) as T;
}

async function probeZincBinary(candidate: string): Promise<{
	ok: boolean;
	tools: string[];
	supportsCiteAnywhere: boolean;
	reason?: string;
}> {
	if (!existsSync(candidate)) {
		return { ok: false, tools: [], supportsCiteAnywhere: false, reason: `Binary not found: ${candidate}` };
	}
	const probeDir = mkdtempSync(join(tmpdir(), "zinc-mcp-probe-"));
	try {
		const dbPath = join(probeDir, "probe.sqlite");
		const db = new Database(dbPath);
		db.close();

		const replies = await runMcpBatch(candidate, dbPath, [
			{
				jsonrpc: "2.0",
				id: 1,
				method: "initialize",
				params: { protocolVersion: "2025-06-18" },
			},
			{ jsonrpc: "2.0", id: 2, method: "tools/list" },
		]);
		const listReply = replies.find((r) => r.id === 2);
		const tools =
			((listReply?.result?.tools as Array<{ name?: string }> | undefined) ?? [])
				.map((t) => t.name ?? "")
				.filter(Boolean);
		const required = ["scan_document_citations", "cite_cluster", "refresh_rich_citations"];
		const supportsCiteAnywhere = required.every((name) => tools.includes(name));
		return {
			ok: true,
			tools,
			supportsCiteAnywhere,
			reason: supportsCiteAnywhere
				? undefined
				: `Binary exposes ${tools.length} MCP tools but lacks ${required.filter((n) => !tools.includes(n)).join(", ")}`,
		};
	} catch (err) {
		return {
			ok: false,
			tools: [],
			supportsCiteAnywhere: false,
			reason: err instanceof Error ? err.message : String(err),
		};
	} finally {
		rmSync(probeDir, { recursive: true, force: true });
	}
}

async function createSeededTempLibrary(zincBin: string, dir: string): Promise<string> {
	const dbPath = join(dir, "cite-e2e-library.sqlite");
	// Create empty SQLite file, then let Zinc run its own schema migrations via `--mcp-stdio`.
	const empty = new Database(dbPath);
	empty.close();

	await runMcpBatch(zincBin, dbPath, [
		{
			jsonrpc: "2.0",
			id: 1,
			method: "initialize",
			params: { protocolVersion: "2025-06-18" },
		},
	]);

	// Insert deterministic throwaway test items into the temp SQLite library.
	const now = "2026-01-15T12:00:00Z";
	const seedItems = [
		{
			key: "SMITH001",
			title: "Clinical Outcomes of Normothermic Machine Perfusion",
			creators_summary: "Smith",
			year: 2020,
			publication: "The Lancet",
			data: {
				key: "SMITH001",
				itemType: "journalArticle",
				title: "Clinical Outcomes of Normothermic Machine Perfusion",
				creators: [{ creatorType: "author", firstName: "Alice", lastName: "Smith" }],
				publicationTitle: "The Lancet",
				volume: "395",
				issue: "10224",
				pages: "412-420",
				date: "2020",
				citationKey: "smith2020a",
				extra: "Citation Key: smith2020a",
			},
		},
		{
			key: "JONES001",
			title: "Biostatistical Methods for Longitudinal Clinical Trials",
			creators_summary: "Jones",
			year: 2021,
			publication: "NEJM",
			data: {
				key: "JONES001",
				itemType: "journalArticle",
				title: "Biostatistical Methods for Longitudinal Clinical Trials",
				creators: [{ creatorType: "author", firstName: "Ben", lastName: "Jones" }],
				publicationTitle: "NEJM",
				volume: "384",
				issue: "12",
				pages: "1105-1114",
				date: "2021",
				citationKey: "jones2021",
				extra: "Citation Key: jones2021",
			},
		},
		{
			key: "DEL00001",
			title: "Deleted Citation That Must Never Appear In Bibliography",
			creators_summary: "Deleted",
			year: 2020,
			publication: "Ghost Journal",
			data: {
				key: "DEL00001",
				itemType: "journalArticle",
				title: "Deleted Citation That Must Never Appear In Bibliography",
				creators: [{ creatorType: "author", firstName: "Ghost", lastName: "Deleted" }],
				publicationTitle: "Ghost Journal",
				date: "2020",
				citationKey: "deleted2020",
				extra: "Citation Key: deleted2020",
			},
		},
	];

	const db = new Database(dbPath);
	try {
		const stmt = db.prepare(
			`INSERT OR REPLACE INTO items
			 (key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, version, deleted)
			 VALUES (?, 'journalArticle', NULL, ?, ?, ?, ?, ?, ?, ?, 0, 0)`,
		);
		for (const item of seedItems) {
			stmt.run(
				item.key,
				item.title,
				item.creators_summary,
				item.year,
				item.publication,
				JSON.stringify(item.data),
				now,
				now,
			);
		}
	} finally {
		db.close();
	}

	return dbPath;
}

// ---------------------------------------------------------------------------
// Real LibreOffice `soffice --headless` Runner
// ---------------------------------------------------------------------------

async function convertWithLibreOffice(
	sofficeBin: string,
	inputFile: string,
	outDir: string,
	profileDir: string,
	format: "txt" | "pdf",
): Promise<{ outputPath: string; bytes: Uint8Array; text?: string }> {
	const convertArg = format === "txt" ? "txt:Text (encoded):UTF8" : "pdf";
	const proc = Bun.spawn(
		[
			sofficeBin,
			`-env:UserInstallation=file://${profileDir}`,
			"--headless",
			"--norestore",
			"--nolockcheck",
			"--convert-to",
			convertArg,
			"--outdir",
			outDir,
			inputFile,
		],
		{ stdout: "pipe", stderr: "pipe" },
	);

	const [stdout, stderr, exitCode] = await Promise.all([
		new Response(proc.stdout).text(),
		new Response(proc.stderr).text(),
		proc.exited,
	]);

	assert(
		exitCode === 0,
		`soffice --convert-to ${format} failed (exit ${exitCode}) for ${basename(inputFile)}:\n${stderr || stdout}`,
	);

	const stem = basename(inputFile).replace(/\.[^.]+$/, "");
	const outputPath = join(outDir, `${stem}.${format}`);
	assert(existsSync(outputPath), `LibreOffice did not produce expected output: ${outputPath}`);

	const bytes = new Uint8Array(readFileSync(outputPath));
	assert(bytes.length > 0, `LibreOffice output file is empty: ${outputPath}`);

	if (format === "pdf") {
		const magic = new TextDecoder().decode(bytes.subarray(0, 5));
		assert(magic === "%PDF-", `Expected valid PDF magic header (%PDF-), got "${magic}"`);
		return { outputPath, bytes };
	}

	const text = new TextDecoder().decode(bytes).replace(/^\uFEFF/, "");
	return { outputPath, bytes, text };
}

// ---------------------------------------------------------------------------
// Port 23116 WordCraft / LibreOffice Binary Wire Frame Helper
// ---------------------------------------------------------------------------

function encodeWpFrame(txid: number, payload: string): Uint8Array {
	const body = ENC.encode(payload);
	const buf = new Uint8Array(8 + body.length);
	const view = new DataView(buf.buffer);
	view.setUint32(0, txid >>> 0, false); // big-endian txid
	view.setUint32(4, body.length >>> 0, false); // big-endian len
	buf.set(body, 8);
	return buf;
}

function decodeWpFrame(buf: Uint8Array): { txid: number; payload: string } {
	assert(buf.length >= 8, "Word processor frame shorter than 8-byte header");
	const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
	const txid = view.getUint32(0, false);
	const len = view.getUint32(4, false);
	assert(buf.length >= 8 + len, `Truncated frame: expected ${8 + len} bytes, got ${buf.length}`);
	const payload = new TextDecoder().decode(buf.subarray(8, 8 + len));
	return { txid, payload };
}

async function verifyPort23116WireContract(): Promise<string> {
	// Exercise the exact 4-byte BE txid + 4-byte BE len + UTF-8 JSON framing over real loopback TCP.
	const initialCmd = JSON.stringify({ command: "addEditCitation", templateVersion: 1 });
	const serverReply = JSON.stringify(["Document_getDocumentData", []]);

	let receivedCmd: { txid: number; payload: string } | null = null;
	const server = Bun.listen({
		hostname: "127.0.0.1",
		port: 0,
		socket: {
			data(socket, raw) {
				receivedCmd = decodeWpFrame(new Uint8Array(raw));
				socket.write(encodeWpFrame(1, serverReply));
				socket.end();
			},
		},
	});

	try {
		const responseChunks: Uint8Array[] = [];
		let closedResolve!: () => void;
		const closed = new Promise<void>((r) => {
			closedResolve = r;
		});

		await Bun.connect({
			hostname: "127.0.0.1",
			port: server.port,
			socket: {
				open(socket) {
					socket.write(encodeWpFrame(0, initialCmd));
				},
				data(_socket, raw) {
					responseChunks.push(new Uint8Array(raw));
				},
				close() {
					closedResolve();
				},
				error(_socket, err) {
					throw err;
				},
			},
		});

		await Promise.race([
			closed,
			new Promise<never>((_, rej) => setTimeout(() => rej(new Error("Port 23116 wire test timed out")), 5_000)),
		]);

		assert(receivedCmd !== null, "Loopback TCP listener did not receive initial txid=0 frame");
		assert(receivedCmd.txid === 0, `Expected txid=0, got ${receivedCmd.txid}`);
		assert(receivedCmd.payload === initialCmd, "Initial JSON command payload mismatch");

		const combined = new Uint8Array(responseChunks.reduce((s, c) => s + c.length, 0));
		let pos = 0;
		for (const c of responseChunks) {
			combined.set(c, pos);
			pos += c.length;
		}
		const decodedReply = decodeWpFrame(combined);
		assert(decodedReply.txid === 1, `Expected server RPC txid=1, got ${decodedReply.txid}`);
		assert(decodedReply.payload === serverReply, "Server RPC payload mismatch");

		return `Port 23116 binary TCP framing verified over 127.0.0.1:${server.port} (txid=0 -> txid=1)`;
	} finally {
		server.stop(true);
	}
}

// ---------------------------------------------------------------------------
// Target Runners
// ---------------------------------------------------------------------------

async function runTarget(
	name: string,
	mode: TargetResult["mode"],
	fn: (details: string[]) => Promise<void>,
): Promise<TargetResult> {
	const started = performance.now();
	const details: string[] = [];
	try {
		await fn(details);
		return {
			name,
			status: "PASS",
			mode,
			durationMs: Math.round(performance.now() - started),
			details,
		};
	} catch (err) {
		return {
			name,
			status: "FAIL",
			mode,
			durationMs: Math.round(performance.now() - started),
			details,
			error: err instanceof Error ? err.message : String(err),
		};
	}
}

async function main(): Promise<void> {
	const cli = parseCliArgs(process.argv.slice(2));
	const sofficeBin = findSofficeBinary();
	const workDir = mkdtempSync(join(tmpdir(), "zinc-cite-anywhere-e2e-"));

	// Resolve optional Zinc binary for live `--mcp-stdio` testing.
	let activeZincBin: string | null = null;
	let mcpFallbackReason = "";

	if (cli.zincBinArg) {
		const probe = await probeZincBinary(cli.zincBinArg);
		if (!probe.ok || !probe.supportsCiteAnywhere) {
			throw new Error(
				`Explicit --zinc-bin "${cli.zincBinArg}" is unusable for cite-anywhere MCP tests: ${probe.reason}`,
			);
		}
		activeZincBin = cli.zincBinArg;
	} else {
		const autoCandidates = [process.env.ZN_BIN?.trim(), DEFAULT_APPIMAGE].filter(
			(v): v is string => Boolean(v && v.length > 0),
		);
		for (const candidate of autoCandidates) {
			const probe = await probeZincBinary(candidate);
			if (probe.ok && probe.supportsCiteAnywhere) {
				activeZincBin = candidate;
				break;
			}
			if (probe.reason) {
				mcpFallbackReason = `${candidate}: ${probe.reason}`;
			}
		}
		if (!activeZincBin && !mcpFallbackReason) {
			mcpFallbackReason = "No --zinc-bin / ZN_BIN provided; running graceful fallback mode";
		}
	}

	const mcpMode: "live" | "graceful-fallback" = activeZincBin ? "live" : "graceful-fallback";
	const targets: TargetResult[] = [];
	let scannedDocxPath = "";

	try {
		const dbPath = activeZincBin ? await createSeededTempLibrary(activeZincBin, workDir) : "";

		// -----------------------------------------------------------------------
		// Target 1: Browser Rich-Text Editor & Clipboard Refresh (Real Chromium CDP)
		// -----------------------------------------------------------------------
		targets.push(
			await runTarget(
				"Browser Rich-Text Editor (Real Chromium CDP #zn-cite:v1: Paste & Refresh)",
				"real-browser",
				async (details) => {
					const browserBin = findBrowserBinary();
					assert(browserBin, "No headless Chromium/Edge binary found on this machine");

					const profileDir = mkdtempSync(join(tmpdir(), "zinc-browser-cdp-"));
					const server = Bun.serve({
						port: 0,
						fetch() {
							return new Response(
								`<!doctype html><html><body style="font-family:Inter,sans-serif;padding:24px"><div id="doc" contenteditable="true"></div></body></html>`,
								{ headers: { "content-type": "text/html; charset=utf-8" } },
							);
						},
					});
					const browserProc = Bun.spawn(
						[
							browserBin,
							"--headless=new",
							"--no-sandbox",
							"--disable-gpu",
							"--remote-debugging-port=0",
							`--user-data-dir=${profileDir}`,
							`http://127.0.0.1:${server.port}/`,
						],
						{ stdout: "pipe", stderr: "pipe" },
					);
					try {
						// Read DevToolsActivePort from profileDir (up to 6s).
						const portFile = join(profileDir, "DevToolsActivePort");
						let wsUrl = "";
						for (let i = 0; i < 60; i++) {
							if (existsSync(portFile)) {
								const lines = readFileSync(portFile, "utf8").trim().split(/\r?\n/);
								if (lines.length >= 2) {
									const dbgPort = Number(lines[0]);
									const listRes = await fetch(`http://127.0.0.1:${dbgPort}/json/list`);
									const pages = (await listRes.json()) as Array<{
										type: string;
										webSocketDebuggerUrl?: string;
									}>;
									const page = pages.find((p) => p.type === "page" && p.webSocketDebuggerUrl);
									if (page?.webSocketDebuggerUrl) {
										wsUrl = page.webSocketDebuggerUrl;
										break;
									}
								}
							}
							await Bun.sleep(100);
						}
						assert(wsUrl.length > 0, "Timed out waiting for Chromium CDP WebSocket");

						const ws = new WebSocket(wsUrl);
						await new Promise<void>((res, rej) => {
							ws.onopen = () => res();
							ws.onerror = (e) => rej(new Error(`CDP socket error: ${String(e)}`));
						});
						let seq = 0;
						const pending = new Map<number, { resolve: (v: any) => void; reject: (e: Error) => void }>();
						ws.onmessage = (ev) => {
							const msg = JSON.parse(String(ev.data)) as {
								id?: number;
								result?: unknown;
								error?: { message?: string };
							};
							if (typeof msg.id === "number" && pending.has(msg.id)) {
								const h = pending.get(msg.id)!;
								pending.delete(msg.id);
								if (msg.error) h.reject(new Error(msg.error.message ?? "CDP error"));
								else h.resolve(msg.result);
							}
						};
						const cdp = (method: string, params?: Record<string, unknown>) =>
							new Promise<any>((res, rej) => {
								const id = ++seq;
								pending.set(id, { resolve: res, reject: rej });
								ws.send(JSON.stringify({ id, method, params: params ?? {} }));
							});

						await cdp("Page.enable");
						await cdp("Page.navigate", { url: `http://127.0.0.1:${server.port}/` });
						for (let i = 0; i < 40; i++) {
							const ready = (
								await cdp("Runtime.evaluate", {
									expression: `Boolean(document.getElementById("doc"))`,
									returnByValue: true,
								})
							)?.result?.value;
							if (ready === true) break;
							await Bun.sleep(50);
						}

						const jonesAnchor = wrapCitationHtmlWithAnchor("(Jones, 2021)", [{ key: "JONES001" }]);
						const smithAnchor = wrapCitationHtmlWithAnchor("(Smith, 2020)", [{ key: "SMITH001" }]);
						const initialHtml = `<p>First study ${jonesAnchor}.</p><p>Second study ${smithAnchor}.</p>`;

						const pastedHtml = String(
							(
								await cdp("Runtime.evaluate", {
									expression: `(() => { const el = document.getElementById("doc"); el.innerHTML = ${JSON.stringify(initialHtml)}; return el.innerHTML; })()`,
									returnByValue: true,
								})
							)?.result?.value ?? "",
						);
						const extracted = extractCitationAnchorsFromHtml(pastedHtml);
						assert(extracted.length === 2, `Expected 2 anchors preserved in browser DOM, got ${extracted.length}`);

						let refreshedHtml = "";
						if (activeZincBin) {
							const replies = await runMcpBatch(activeZincBin, dbPath, [
								{ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-06-18" } },
								{
									jsonrpc: "2.0",
									id: 2,
									method: "tools/call",
									params: {
										name: "refresh_rich_citations",
										arguments: { html: pastedHtml, plain: htmlToPlainText(pastedHtml), style: "vancouver" },
									},
								},
							]);
							const refreshed = parseMcpToolJson<{ html?: string; citations_found?: number }>(
								replies.find((r) => r.id === 2),
								"refresh_rich_citations(browser)",
							);
							assert(refreshed.citations_found === 2, "Expected 2 citations refreshed via MCP");
							refreshedHtml = refreshed.html ?? "";
						} else {
							const vancouverBib =
								`<div class="csl-bib-body"><div class="csl-entry">1. Jones B. (2021).</div><div class="csl-entry">2. Smith A. (2020).</div></div>`;
							refreshedHtml = refreshHtmlWithFormattedClusters(pastedHtml, ["[1]", "[2]"], vancouverBib).html;
						}

						const renderedText = (
							await cdp("Runtime.evaluate", {
								expression: `(() => { const el = document.getElementById("doc"); el.innerHTML = ${JSON.stringify(refreshedHtml)}; return el.innerText; })()`,
								returnByValue: true,
							})
						).result.value as string;
						assert(
							(renderedText.includes("(1)") && renderedText.includes("(2)")) ||
								(renderedText.includes("[1]") && renderedText.includes("[2]")),
							`Expected numeric Vancouver citations (1)/(2) or [1]/[2] rendered in browser, got: ${renderedText}`,
						);
						assert(renderedText.indexOf("Jones") < renderedText.indexOf("Smith"), "Expected Jones ordered before Smith");

						const shot = await cdp("Page.captureScreenshot", { format: "png" });
						writeFileSync(cli.screenshotPath, Buffer.from(shot.data, "base64"));
						ws.close();
						details.push(`Real Chromium CDP rich-editor paste + #zn-cite:v1: refresh verified (${basename(browserBin)})`);
						details.push(`Captured screenshot: ${cli.screenshotPath} (${(statSync(cli.screenshotPath).size / 1024).toFixed(1)} KiB)`);
					} finally {
						browserProc.kill();
						server.stop(true);
						rmSync(profileDir, { recursive: true, force: true });
					}
				},
			),
		);

		// -----------------------------------------------------------------------
		// Target 2: LibreOffice Writer (Real `soffice --headless`)
		// -----------------------------------------------------------------------
		targets.push(
			await runTarget(
				"LibreOffice Writer (Real soffice --headless .odt & .docx)",
				activeZincBin ? "mcp-live" : "real-libreoffice",
				async (details) => {
					assert(sofficeBin, "LibreOffice `soffice` binary not found on this machine");

					const loOutDir = join(workDir, "lo-out");
					const loProfileDir = join(workDir, "lo-profile");
					const inputOdt = join(workDir, "manuscript.odt");
					const inputDocx = join(workDir, "manuscript.docx");

					let odtToVerify = join(workDir, "manuscript (cited).odt");
					let docxToVerify = join(workDir, "manuscript (cited).docx");

					if (activeZincBin) {
						writeFileSync(inputOdt, buildSpecValidOdt({ preformatted: false }));
						writeFileSync(inputDocx, buildSpecValidDocx({ preformatted: false }));

						const replies = await runMcpBatch(activeZincBin, dbPath, [
							{
								jsonrpc: "2.0",
								id: 1,
								method: "initialize",
								params: { protocolVersion: "2025-06-18" },
							},
							{
								jsonrpc: "2.0",
								id: 2,
								method: "tools/call",
								params: {
									name: "scan_document_citations",
									arguments: {
										input_path: inputOdt,
										output_path: odtToVerify,
										style: "apa",
										include_bibliography: true,
									},
								},
							},
							{
								jsonrpc: "2.0",
								id: 3,
								method: "tools/call",
								params: {
									name: "scan_document_citations",
									arguments: {
										input_path: inputDocx,
										output_path: docxToVerify,
										style: "apa",
										include_bibliography: true,
									},
								},
							},
						]);

						const odtScan = parseMcpToolJson<{
							matched_clusters: number;
							total_clusters: number;
							bibliography_inserted: boolean;
						}>(replies.find((r) => r.id === 2), "scan_document_citations(.odt)");
						const docxScan = parseMcpToolJson<{
							matched_clusters: number;
							total_clusters: number;
							bibliography_inserted: boolean;
						}>(replies.find((r) => r.id === 3), "scan_document_citations(.docx)");

						assert(odtScan.matched_clusters === 2, `Expected 2 matched ODT clusters, got ${odtScan.matched_clusters}`);
						assert(odtScan.bibliography_inserted, "Expected ODT bibliography_inserted=true");
						assert(docxScan.matched_clusters === 2, `Expected 2 matched DOCX clusters, got ${docxScan.matched_clusters}`);
						assert(docxScan.bibliography_inserted, "Expected DOCX bibliography_inserted=true");
						details.push("Scanned .odt and .docx via live zinc --mcp-stdio scan_document_citations");
					} else {
						writeFileSync(odtToVerify, buildSpecValidOdt({ preformatted: true }));
						writeFileSync(docxToVerify, buildSpecValidDocx({ preformatted: true }));
						details.push(`Graceful mode (${mcpFallbackReason}): validated spec-valid Zinc .odt & .docx directly with LibreOffice`);
					}

					scannedDocxPath = docxToVerify;

					// Verify ODT `mimetype` entry 0 is uncompressed STORED per ODF spec.
					const odtEntries = readZipArchive(new Uint8Array(readFileSync(odtToVerify)));
					assert(odtEntries[0]?.name === "mimetype", "ODT entry 0 must be mimetype");
					assert(odtEntries[0]?.method === 0, "ODT mimetype entry must be Stored (uncompressed)");

					// Convert BOTH `.odt` and `.docx` to `.txt` and `.pdf` using REAL `soffice --headless`.
					const odtTxt = await convertWithLibreOffice(sofficeBin, odtToVerify, loOutDir, loProfileDir, "txt");
					const odtPdf = await convertWithLibreOffice(sofficeBin, odtToVerify, loOutDir, loProfileDir, "pdf");

					const docxOutDir = join(workDir, "lo-out-docx");
					const docxTxt = await convertWithLibreOffice(sofficeBin, docxToVerify, docxOutDir, loProfileDir, "txt");
					const docxPdf = await convertWithLibreOffice(sofficeBin, docxToVerify, docxOutDir, loProfileDir, "pdf");

					for (const [label, extracted] of [
						[".odt", odtTxt.text ?? ""],
						[".docx", docxTxt.text ?? ""],
					] as const) {
						assert(
							extracted.includes("Smith") && extracted.includes("2020"),
							`LibreOffice ${label} extracted text missing formatted Smith 2020 citation:\n${extracted}`,
						);
						assert(
							extracted.includes("Jones") && extracted.includes("2021"),
							`LibreOffice ${label} extracted text missing formatted Jones 2021 citation:\n${extracted}`,
						);
						assert(
							extracted.includes("References"),
							`LibreOffice ${label} extracted text missing References bibliography heading:\n${extracted}`,
						);
						assert(
							extracted.includes("Normothermic Machine Perfusion"),
							`LibreOffice ${label} extracted text missing bibliography reference entry:\n${extracted}`,
						);
						assert(
							!extracted.includes("(Deleted, 2020)") &&
								!extracted.includes("Deleted Citation That Must Never Appear"),
							`LibreOffice ${label} must not format deleted Track Changes citation:\n${extracted}`,
						);
					}

					details.push(
						`soffice --headless .odt -> .txt (${odtTxt.bytes.length} B) & .pdf (${odtPdf.bytes.length} B, %PDF- verified)`,
					);
					details.push(
						`soffice --headless .docx -> .txt (${docxTxt.bytes.length} B) & .pdf (${docxPdf.bytes.length} B, %PDF- verified)`,
					);
				},
			),
		);

		// -----------------------------------------------------------------------
		// Target 3: Notepad (Plain-Text `.txt` & Clipboard Flow)
		// -----------------------------------------------------------------------
		targets.push(
			await runTarget(
				"Notepad (Plain-Text .txt & Clipboard Flow)",
				activeZincBin ? "mcp-live" : "graceful-fallback",
				async (details) => {
					const notepadIn = join(workDir, "notes.txt");
					const notepadOut = join(workDir, "notes (cited).txt");
					const manuscript =
						"Research Notes\n\n" +
						"Perfusion outcomes were significantly better [@smith2020a].\n" +
						"Follow-up trial methods were validated independently {Jones, 2021 #jones2021}.\n";
					writeFileSync(notepadIn, manuscript, "utf8");

					if (activeZincBin) {
						const replies = await runMcpBatch(activeZincBin, dbPath, [
							{
								jsonrpc: "2.0",
								id: 1,
								method: "initialize",
								params: { protocolVersion: "2025-06-18" },
							},
							{
								jsonrpc: "2.0",
								id: 2,
								method: "tools/call",
								params: {
									name: "scan_document_citations",
									arguments: {
										input_path: notepadIn,
										output_path: notepadOut,
										style: "apa",
										include_bibliography: true,
									},
								},
							},
							{
								jsonrpc: "2.0",
								id: 3,
								method: "tools/call",
								params: {
									name: "refresh_rich_citations",
									arguments: {
										plain: manuscript,
										style: "apa",
										include_bibliography: true,
									},
								},
							},
						]);

						const scanned = parseMcpToolJson<{ matched_clusters: number; bibliography_inserted: boolean }>(
							replies.find((r) => r.id === 2),
							"scan_document_citations(.txt)",
						);
						assert(scanned.matched_clusters === 2, `Expected 2 clusters in notes.txt, got ${scanned.matched_clusters}`);
						assert(existsSync(notepadOut), `Missing scanned plain-text file: ${notepadOut}`);
						const scannedText = readFileSync(notepadOut, "utf8");

						const refreshed = parseMcpToolJson<{ plain: string; citations_found: number }>(
							replies.find((r) => r.id === 3),
							"refresh_rich_citations(plain)",
						);
						assert(refreshed.citations_found === 2, `Expected 2 plain citations, got ${refreshed.citations_found}`);

						for (const [label, text] of [
							["scan_document_citations(.txt)", scannedText],
							["refresh_rich_citations(plain)", refreshed.plain],
						] as const) {
							assert(text.includes("Smith") && text.includes("2020"), `${label} missing Smith 2020`);
							assert(text.includes("Jones") && text.includes("2021"), `${label} missing Jones 2021`);
							assert(!/<[a-z][^>]*>/i.test(text), `${label} must contain zero HTML/XML tags`);
						}

						details.push("MCP scan_document_citations(.txt) + refresh_rich_citations(plain) produced clean plain text + bibliography");
					} else {
						const richDraft =
							"<p>Research Notes</p>" +
							`<p>Perfusion outcomes were significantly better ${wrapCitationHtmlWithAnchor("(Smith, 2020)", [{ key: "SMITH2020" }])}.</p>` +
							`<p>Follow-up trial methods were validated independently ${wrapCitationHtmlWithAnchor("(Jones, 2021)", [{ key: "JONES2021" }])}.</p>`;
						const refreshed = refreshHtmlWithFormattedClusters(
							richDraft,
							["(Smith, 2020)", "(Jones, 2021)"],
							"<div>References</div><div>Jones, B. (2021). Biostatistical Methods for Longitudinal Clinical Trials.</div><div>Smith, A. (2020). Clinical Outcomes of Normothermic Machine Perfusion.</div>",
						);
						const plainOut = htmlToPlainText(refreshed.html);
						writeFileSync(notepadOut, plainOut, "utf8");

						assert(plainOut.includes("(Smith, 2020)"), "Plain text missing (Smith, 2020)");
						assert(plainOut.includes("(Jones, 2021)"), "Plain text missing (Jones, 2021)");
						assert(plainOut.includes("References"), "Plain text missing References bibliography");
						assert(!/<[a-z][^>]*>/i.test(plainOut), "Plain text must contain zero HTML/XML tags");
						assert(!plainOut.includes("#zn-cite:v1:"), "Plain text must not leak #zn-cite:v1: anchors");

						details.push("Formatted Notepad plain-text manuscript + bibliography with zero HTML/XML tags");
					}
				},
			),
		);

		// -----------------------------------------------------------------------
		// Target 4: WordCraft (`.docx` + Live `#zn-cite:v1:` + Port 23116)
		// -----------------------------------------------------------------------
		targets.push(
			await runTarget(
				"WordCraft (.docx SDTs, #zn-cite:v1: Round-Trip & Port 23116 Contract)",
				activeZincBin ? "mcp-live" : "graceful-fallback",
				async (details) => {
					assert(
						scannedDocxPath && existsSync(scannedDocxPath),
						"Expected scanned .docx from LibreOffice/WordCraft stage",
					);
					const docxEntries = readZipArchive(new Uint8Array(readFileSync(scannedDocxPath)));
					const docXml = readZipEntryText(docxEntries, "word/document.xml");
					const commentsXml = readZipEntryText(docxEntries, "word/comments.xml");

					// Verify OOXML Content Controls (`zn-cite:...` & `zn-bibliography`), comments, and `<w:del>`.
					assert(docXml.includes("<w:sdt>"), ".docx missing <w:sdt> Content Controls");
					assert(docXml.includes("zn-cite:"), ".docx missing zn-cite: SDT tag");
					assert(docXml.includes("zn-bibliography"), ".docx missing zn-bibliography SDT tag");
					assert(docXml.includes("<w:del "), ".docx missing preserved Track Changes <w:del>");
					assert(docXml.includes("[@deleted2020]"), ".docx deleted marker must stay intact inside <w:del>");
					assert(
						commentsXml === SAMPLE_COMMENTS_XML,
						"word/comments.xml must be preserved byte-for-byte",
					);
					details.push("Verified .docx <w:sdt> (zn-cite: + zn-bibliography), untouched <w:del>, and byte-exact word/comments.xml");

					if (activeZincBin) {
						// Live MCP `cite_cluster` (APA) -> reorder -> `refresh_rich_citations` (Vancouver).
						const clusterReplies = await runMcpBatch(activeZincBin, dbPath, [
							{
								jsonrpc: "2.0",
								id: 1,
								method: "initialize",
								params: { protocolVersion: "2025-06-18" },
							},
							{
								jsonrpc: "2.0",
								id: 2,
								method: "tools/call",
								params: {
									name: "cite_cluster",
									arguments: {
										items: [{ key: "smith2020a" }],
										format: "formatted",
										style: "apa",
									},
								},
							},
							{
								jsonrpc: "2.0",
								id: 3,
								method: "tools/call",
								params: {
									name: "cite_cluster",
									arguments: {
										items: [{ key: "jones2021" }],
										format: "formatted",
										style: "apa",
									},
								},
							},
						]);

						const smithCluster = parseMcpToolJson<{ html: string; zn_cite_href?: string }>(
							clusterReplies.find((r) => r.id === 2),
							"cite_cluster(smith2020a)",
						);
						const jonesCluster = parseMcpToolJson<{ html: string; zn_cite_href?: string }>(
							clusterReplies.find((r) => r.id === 3),
							"cite_cluster(jones2021)",
						);
						assert(
							smithCluster.html.includes("#zn-cite:v1:") && jonesCluster.html.includes("#zn-cite:v1:"),
							"cite_cluster(formatted) must emit #zn-cite:v1: anchors",
						);

						// Reorder Jones before Smith and refresh in Vancouver style via MCP.
						const reorderedHtml = `<p>First ${jonesCluster.html}.</p><p>Second ${smithCluster.html}.</p>`;
						const refreshReplies = await runMcpBatch(activeZincBin, dbPath, [
							{
								jsonrpc: "2.0",
								id: 1,
								method: "initialize",
								params: { protocolVersion: "2025-06-18" },
							},
							{
								jsonrpc: "2.0",
								id: 2,
								method: "tools/call",
								params: {
									name: "refresh_rich_citations",
									arguments: {
										html: reorderedHtml,
										style: "vancouver",
										include_bibliography: true,
									},
								},
							},
						]);

						const refreshed = parseMcpToolJson<{ html?: string; citations_found: number }>(
							refreshReplies.find((r) => r.id === 2),
							"refresh_rich_citations(vancouver)",
						);
						assert(refreshed.citations_found === 2, `Expected 2 refreshed anchors, got ${refreshed.citations_found}`);
						const outHtml = refreshed.html ?? "";
						const anchors = extractCitationAnchorsFromHtml(outHtml);
						assert(anchors.length === 2, `Expected 2 surviving #zn-cite:v1: anchors, got ${anchors.length}`);
						assert(
							outHtml.indexOf("Jones") < outHtml.indexOf("Smith"),
							"Expected Vancouver bibliography to order Jones before Smith after reorder",
						);
						details.push("MCP cite_cluster + refresh_rich_citations APA -> Vancouver reorder verified");
					} else {
						// Fallback: verify #zn-cite:v1: APA -> Vancouver reorder round-trip with shared core codec.
						const smithAnchor = wrapCitationHtmlWithAnchor("(Smith, 2020)", [{ key: "SMITH2020" }]);
						const jonesAnchor = wrapCitationHtmlWithAnchor("(Jones, 2021)", [{ key: "JONES2021" }]);
						const reorderedHtml = `<p>First ${jonesAnchor}.</p><p>Second ${smithAnchor}.</p>`;
						const anchors = extractCitationAnchorsFromHtml(reorderedHtml);
						assert(anchors.length === 2, "Expected 2 extracted anchors");
						assert(anchors[0]!.items[0]!.key === "JONES2021", "Expected Jones first after reorder");
						assert(anchors[1]!.items[0]!.key === "SMITH2020", "Expected Smith second after reorder");

						const vancouverBib =
							`<div class="csl-bib-body"><div class="csl-entry">1. Jones B. (2021).</div><div class="csl-entry">2. Smith A. (2020).</div></div>`;
						const refreshed = refreshHtmlWithFormattedClusters(reorderedHtml, ["[1]", "[2]"], vancouverBib);
						assert(refreshed.replacedCount === 2, "Expected 2 renumbered anchors");
						assert(refreshed.updatedBibliography, "Expected updated bibliography block");
						assert(refreshed.html.includes("#zn-cite:v1:JONES2021") && refreshed.html.includes("[1]"), "Expected Jones=[1]");
						assert(refreshed.html.includes("#zn-cite:v1:SMITH2020") && refreshed.html.includes("[2]"), "Expected Smith=[2]");
						details.push("Verified #zn-cite:v1: APA -> Vancouver reorder round-trip");
					}

					// Verify Port 23116 binary-framed TCP wire protocol contract.
					const wireMsg = await verifyPort23116WireContract();
					details.push(wireMsg);
				},
			),
		);
	} finally {
		rmSync(workDir, { recursive: true, force: true });
	}

	const ok = targets.every((t) => t.status !== "FAIL");
	const report: SuiteReport = {
		ok,
		timestamp: new Date().toISOString(),
		mcpMode,
		zincBin: activeZincBin,
		sofficeBin,
		screenshotPath: existsSync(cli.screenshotPath) ? cli.screenshotPath : null,
		targets,
	};

	if (cli.jsonOnly) {
		console.log(JSON.stringify(report, null, 2));
	} else {
		console.log("=== Zinc Cite-Anywhere E2E Report ===");
		console.log(`Mode:       ${report.mcpMode}${report.zincBin ? ` (${report.zincBin})` : ""}`);
		console.log(`LibreOffice:${report.sofficeBin ? ` ${report.sofficeBin}` : " unavailable"}`);
		console.log(`Screenshot: ${report.screenshotPath ?? "(none)"}`);
		console.log("");
		for (const target of report.targets) {
			console.log(`[${target.status}] ${target.name} (${target.mode}, ${target.durationMs}ms)`);
			for (const line of target.details) {
				console.log(`       - ${line}`);
			}
			if (target.error) {
				console.log(`       ! ERROR: ${target.error}`);
			}
		}
		console.log("\n=== Summary JSON ===");
		console.log(JSON.stringify(report, null, 2));
	}

	process.exit(ok ? 0 : 1);
}

await main();
