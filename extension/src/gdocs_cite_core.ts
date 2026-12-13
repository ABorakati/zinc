// SPDX-License-Identifier: Apache-2.0

/**
 * Pure TypeScript core codec and HTML processor for Zinc Google Docs citations.
 *
 * Implements the `#zn-cite:v1:` anchor wire format shared with Zinc Desktop's
 * `zn-cite-runtime`, plus document HTML extraction and bibliography refresh.
 */

export const ZN_CITE_PREFIX = "#zn-cite:v1:";
export const ZN_BIB_START_HREF = "#zn-bib:start";
export const ZN_BIB_END_HREF = "#zn-bib:end";
export const ZN_BIB_START_MARKER = '<a href="#zn-bib:start" style="display:none;"></a>';
export const ZN_BIB_END_MARKER = '<a href="#zn-bib:end" style="display:none;"></a>';

export interface GdocsCiteItem {
	/** Zinc item key (or CSL item id). */
	key: string;
	/** Optional explicit item identifier (`|id=...`). */
	id?: string;
	/** Optional locator value such as `"42"` or `"12-15"` (`|loc=...`). */
	locator?: string;
	/** Optional locator label such as `"chapter"` (`|lbl=...`; omitted when `"page"`). */
	label?: string;
	/** Optional citation prefix (`|pre=...`). */
	prefix?: string;
	/** Optional citation suffix (`|suf=...`). */
	suffix?: string;
	/** Suppress author name (`|sa=1`). */
	suppressAuthor?: boolean;
	/** Author-only mode (`|ao=1`). */
	authorOnly?: boolean;
}

export interface ExtractedAnchor {
	/** Zero-based position in document order. */
	index: number;
	/** Inclusive start offset in the source HTML string. */
	start: number;
	/** Exclusive end offset in the source HTML string. */
	end: number;
	/** Exact matched `<a ...>...</a>` substring. */
	fullMatch: string;
	/** Opening `<a ...>` tag. */
	openTag: string;
	/** Raw `href` value from the source HTML (with HTML entities decoded). */
	href: string;
	/** Normalized `#zn-cite:v1:...` anchor href. */
	canonicalHref: string;
	/** Inner HTML between `<a ...>` and `</a>`. */
	innerHtml: string;
	/** Decoded citation items for this cluster. */
	items: GdocsCiteItem[];
}

export interface RefreshHtmlResult {
	html: string;
	replacedCount: number;
	updatedBibliography: boolean;
}

function safeDecodeURIComponent(value: string): string {
	try {
		return decodeURIComponent(value);
	} catch {
		return value;
	}
}

function decodeHtmlEntitiesBasic(input: string): string {
	return input
		.replace(/&amp;/gi, "&")
		.replace(/&lt;/gi, "<")
		.replace(/&gt;/gi, ">")
		.replace(/&quot;/gi, '"')
		.replace(/&#39;|&apos;/gi, "'")
		.replace(/&#(\d+);/g, (_, dec: string) => {
			const cp = Number(dec);
			return Number.isFinite(cp) && cp >= 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : _;
		})
		.replace(/&#x([0-9a-f]+);/gi, (_, hex: string) => {
			const cp = parseInt(hex, 16);
			return Number.isFinite(cp) && cp >= 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : _;
		});
}

function escapeHtmlAttr(value: string): string {
	return value
		.replace(/&/g, "&amp;")
		.replace(/"/g, "&quot;")
		.replace(/</g, "&lt;")
		.replace(/>/g, "&gt;");
}

/**
 * Encode one or more citation items into the `#zn-cite:v1:` anchor href format:
 *
 * `#zn-cite:v1:<item1>;<item2>`
 *
 * Each item is `<percentEncodedKey>` plus optional `|id=`, `|loc=`, `|lbl=`
 * (omitted when `"page"`), `|pre=`, `|suf=`, `|sa=1`, `|ao=1`.
 */
export function encodeZnCiteHref(items: GdocsCiteItem[]): string {
	const encodedItems: string[] = [];

	for (const item of items) {
		const key = String(item.key ?? "").trim();
		if (!key) continue;

		const parts: string[] = [encodeURIComponent(key)];

		if (typeof item.id === "string" && item.id.length > 0) {
			parts.push(`id=${encodeURIComponent(item.id)}`);
		}
		if (typeof item.locator === "string" && item.locator.length > 0) {
			parts.push(`loc=${encodeURIComponent(item.locator)}`);
		}
		if (typeof item.label === "string") {
			const trimmedLabel = item.label.trim();
			if (trimmedLabel.length > 0 && trimmedLabel.toLowerCase() !== "page") {
				parts.push(`lbl=${encodeURIComponent(trimmedLabel)}`);
			}
		}
		if (typeof item.prefix === "string" && item.prefix.length > 0) {
			parts.push(`pre=${encodeURIComponent(item.prefix)}`);
		}
		if (typeof item.suffix === "string" && item.suffix.length > 0) {
			parts.push(`suf=${encodeURIComponent(item.suffix)}`);
		}
		if (item.suppressAuthor === true) {
			parts.push("sa=1");
		}
		if (item.authorOnly === true) {
			parts.push("ao=1");
		}

		encodedItems.push(parts.join("|"));
	}

	return `${ZN_CITE_PREFIX}${encodedItems.join(";")}`;
}

/**
 * Extract the raw payload after `#zn-cite:v1:` from a bare fragment, a full URL
 * ending in `#zn-cite:v1:...` (e.g. after Google Docs prepends its document URL),
 * or a Google redirect wrapper (`https://www.google.com/url?q=...`).
 */
function extractZnCitePayload(rawHref: string): string | null {
	const href = rawHref.trim();
	if (!href) return null;

	const directIdx = href.indexOf(ZN_CITE_PREFIX);
	if (directIdx !== -1) {
		return href.slice(directIdx + ZN_CITE_PREFIX.length);
	}

	// Tolerate Google redirect URLs (`https://www.google.com/url?q=https%3A%2F%2F...%23zn-cite:v1:...`)
	try {
		const parsed = new URL(href);
		const q = parsed.searchParams.get("q");
		if (q) {
			const nestedIdx = q.indexOf(ZN_CITE_PREFIX);
			if (nestedIdx !== -1) {
				return q.slice(nestedIdx + ZN_CITE_PREFIX.length);
			}
		}
	} catch {
		// Not a full URL; check percent-encoded `#` (`%23zn-cite:v1:`)
	}

	const encodedPrefixMatch = /%23zn-cite(?::|%3a)v1(?::|%3a)/i.exec(href);
	if (encodedPrefixMatch) {
		return safeDecodeURIComponent(
			href.slice(encodedPrefixMatch.index + encodedPrefixMatch[0].length),
		);
	}

	return null;
}

/**
 * Decode a `#zn-cite:v1:` anchor href into its citation items.
 *
 * Accepts:
 * - bare `#zn-cite:v1:...`
 * - full URLs ending in `#zn-cite:v1:...` (e.g. Google Docs prepended document URLs)
 * - `%7C` / `%7c` escaped pipe delimiters
 */
export function decodeZnCiteHref(href: string): GdocsCiteItem[] | null {
	if (typeof href !== "string") return null;
	const payload = extractZnCitePayload(href);
	if (payload === null || payload.trim().length === 0) return null;

	const rawEntries = payload.split(";");
	const items: GdocsCiteItem[] = [];

	for (const rawEntry of rawEntries) {
		if (!rawEntry) continue;

		// Google Docs / URL normalization frequently escapes `|` delimiters in fragments as `%7C`/`%7c`.
		// Only unescape `%7C`/`%7c` that introduces a `field=` segment so literal pipes encoded inside
		// prefix/suffix values (e.g. `a%20%7C%20b`) survive round-trip decoding.
		const normalizedEntry = rawEntry.replace(/%7c(?=[a-z]+=)/gi, "|");
		const segments = normalizedEntry.split("|");
		const rawKey = segments[0] ?? "";
		const key = safeDecodeURIComponent(rawKey).trim();
		if (!key) continue;

		const item: GdocsCiteItem = { key };

		for (let i = 1; i < segments.length; i++) {
			const seg = segments[i]!;
			const eqIdx = seg.indexOf("=");
			if (eqIdx === -1) continue;
			const field = seg.slice(0, eqIdx).trim().toLowerCase();
			const rawVal = seg.slice(eqIdx + 1);
			const val = safeDecodeURIComponent(rawVal);

			switch (field) {
				case "id":
					if (val.length > 0) item.id = val;
					break;
				case "loc":
					if (val.length > 0) item.locator = val;
					break;
				case "lbl": {
					const trimmed = val.trim();
					if (trimmed.length > 0 && trimmed.toLowerCase() !== "page") {
						item.label = trimmed;
					}
					break;
				}
				case "pre":
					if (val.length > 0) item.prefix = val;
					break;
				case "suf":
					if (val.length > 0) item.suffix = val;
					break;
				case "sa":
					if (val === "1" || val.toLowerCase() === "true") {
						item.suppressAuthor = true;
					}
					break;
				case "ao":
					if (val === "1" || val.toLowerCase() === "true") {
						item.authorOnly = true;
					}
					break;
				default:
					// Ignore unknown forward-compatible extension fields
					break;
			}
		}

		items.push(item);
	}

	return items.length > 0 ? items : null;
}

/**
 * Wrap formatted citation HTML inside a transparent `#zn-cite:v1:` anchor tag
 * suitable for pasting into Google Docs.
 */
export function wrapCitationHtmlWithAnchor(formattedHtml: string, items: GdocsCiteItem[]): string {
	const href = encodeZnCiteHref(items);
	if (href === ZN_CITE_PREFIX) {
		return formattedHtml;
	}
	return `<a href="${escapeHtmlAttr(href)}" style="color:inherit;text-decoration:none;">${formattedHtml}</a>`;
}

interface ParsedAnchorSpan {
	start: number;
	end: number;
	openTag: string;
	href: string | null;
	innerHtml: string;
}

/**
 * Scan `<a ...>...</a>` elements in an HTML string while respecting quoted attribute values.
 */
function scanAnchorSpans(html: string): ParsedAnchorSpan[] {
	const spans: ParsedAnchorSpan[] = [];
	const openRe = /<a(?=\s|>)/gi;
	let match: RegExpExecArray | null;

	while ((match = openRe.exec(html)) !== null) {
		const start = match.index;
		let pos = start + 2;
		let quote: string | null = null;
		let tagEnd = -1;

		while (pos < html.length) {
			const ch = html[pos]!;
			if (quote) {
				if (ch === quote) quote = null;
			} else if (ch === '"' || ch === "'") {
				quote = ch;
			} else if (ch === ">") {
				tagEnd = pos;
				break;
			}
			pos++;
		}

		if (tagEnd === -1) break;

		const openTag = html.slice(start, tagEnd + 1);
		const closeRe = /<\/a\s*>/gi;
		closeRe.lastIndex = tagEnd + 1;
		const closeMatch = closeRe.exec(html);
		if (!closeMatch) {
			openRe.lastIndex = tagEnd + 1;
			continue;
		}

		const end = closeMatch.index + closeMatch[0].length;
		const innerHtml = html.slice(tagEnd + 1, closeMatch.index);
		const href = extractHrefAttribute(openTag);

		spans.push({ start, end, openTag, href, innerHtml });
		openRe.lastIndex = end;
	}

	return spans;
}

function extractHrefAttribute(openTag: string): string | null {
	const attrRe = /\bhref\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))/i;
	const m = attrRe.exec(openTag);
	if (!m) return null;
	const raw = m[1] ?? m[2] ?? m[3] ?? "";
	return decodeHtmlEntitiesBasic(raw);
}

function replaceHrefAttribute(openTag: string, newHref: string): string {
	const escaped = escapeHtmlAttr(newHref);
	return openTag.replace(
		/(\bhref\s*=\s*)(?:"[^"]*"|'[^']*'|[^\s"'=<>`]+)/i,
		`$1"${escaped}"`,
	);
}

/**
 * Find all `<a ... href="...#zn-cite:v1:...">...</a>` citation anchors in document order.
 */
export function extractCitationAnchorsFromHtml(html: string): ExtractedAnchor[] {
	if (typeof html !== "string" || !html) return [];
	const spans = scanAnchorSpans(html);
	const results: ExtractedAnchor[] = [];

	for (const span of spans) {
		if (!span.href) continue;
		const items = decodeZnCiteHref(span.href);
		if (!items || items.length === 0) continue;

		results.push({
			index: results.length,
			start: span.start,
			end: span.end,
			fullMatch: html.slice(span.start, span.end),
			openTag: span.openTag,
			href: span.href,
			canonicalHref: encodeZnCiteHref(items),
			innerHtml: span.innerHtml,
			items,
		});
	}

	return results;
}

function findBibliographyBlockRange(html: string): { start: number; end: number } | null {
	// 1. Anchor markers: `<a href="...#zn-bib:start"...>...</a>` ... `<a href="...#zn-bib:end"...>...</a>`
	const spans = scanAnchorSpans(html);
	let startAnchor: ParsedAnchorSpan | null = null;
	for (const span of spans) {
		if (!span.href) continue;
		const lower = span.href.toLowerCase();
		if (!startAnchor && lower.includes(ZN_BIB_START_HREF)) {
			startAnchor = span;
		} else if (startAnchor && lower.includes(ZN_BIB_END_HREF)) {
			return { start: startAnchor.start, end: span.end };
		}
	}

	// 2. HTML comment markers: `<!--zn-bib:start-->` ... `<!--zn-bib:end-->`
	const commentStartRe = /<!--\s*zn-bib:start\s*-->/i;
	const startMatch = commentStartRe.exec(html);
	if (startMatch) {
		const afterStart = startMatch.index + startMatch[0].length;
		const commentEndRe = /<!--\s*zn-bib:end\s*-->/gi;
		commentEndRe.lastIndex = afterStart;
		const endMatch = commentEndRe.exec(html);
		if (endMatch) {
			return {
				start: startMatch.index,
				end: endMatch.index + endMatch[0].length,
			};
		}
	}

	return null;
}

/**
 * Replace each `#zn-cite:v1:` anchor's inner HTML with the matching formatted cluster
 * while preserving its `#zn-cite:v1:...` href, and update (or append) the bibliography block.
 */
export function refreshHtmlWithFormattedClusters(
	html: string,
	formattedClusters: string[],
	bibliographyHtml?: string,
): RefreshHtmlResult {
	const anchors = extractCitationAnchorsFromHtml(html);
	let replacedCount = 0;

	let out = "";
	let cursor = 0;
	for (let i = 0; i < anchors.length; i++) {
		const anchor = anchors[i]!;
		const replacement = formattedClusters[i];
		if (replacement === undefined) {
			continue;
		}
		out += html.slice(cursor, anchor.start);
		const preservedOpenTag = replaceHrefAttribute(anchor.openTag, anchor.canonicalHref);
		out += `${preservedOpenTag}${replacement}</a>`;
		cursor = anchor.end;
		replacedCount++;
	}
	out += html.slice(cursor);

	let updatedBibliography = false;
	const bibContent = typeof bibliographyHtml === "string" ? bibliographyHtml.trim() : "";
	if (bibContent.length > 0) {
		const wrappedBib = `${ZN_BIB_START_MARKER}${bibliographyHtml}${ZN_BIB_END_MARKER}`;
		const existingRange = findBibliographyBlockRange(out);
		if (existingRange) {
			out = out.slice(0, existingRange.start) + wrappedBib + out.slice(existingRange.end);
		} else {
			const bodyCloseIdx = out.search(/<\/body\s*>/i);
			if (bodyCloseIdx !== -1) {
				out = `${out.slice(0, bodyCloseIdx)}\n${wrappedBib}\n${out.slice(bodyCloseIdx)}`;
			} else {
				const sep = out.length > 0 && !out.endsWith("\n") ? "\n" : "";
				out = `${out}${sep}${wrappedBib}`;
			}
		}
		updatedBibliography = true;
	}

	return {
		html: out,
		replacedCount,
		updatedBibliography,
	};
}

/**
 * True only for Google Docs document editor/viewer URLs:
 * `https://docs.google.com/document/d/<id>...` or
 * `https://docs.google.com/document/u/<n>/d/<id>...`.
 */
export function isGoogleDocsDocumentUrl(url: string): boolean {
	if (typeof url !== "string" || !url.trim()) return false;
	let parsed: URL;
	try {
		parsed = new URL(url.trim());
	} catch {
		return false;
	}
	if (parsed.protocol !== "https:") return false;
	if (parsed.hostname.toLowerCase() !== "docs.google.com") return false;
	return /^\/document\/(?:u\/\d+\/)?d\/[^/?#]+/.test(parsed.pathname);
}

const NON_WORD_OFFICE_EXT_RE = /\.(?:xlsx?|xlsm|xlsb|csv|pptx?|ppsx?|potx?|one|pdf)(?:$|[?#])/i;
const WORD_DOC_EXT_RE = /\.(?:docx?|docm|dotx?|rtf|odt)(?:$|[?#])/i;

function hasConflictingOfficeParam(parsed: URL): boolean {
	const app = (parsed.searchParams.get("app") ?? "").trim().toLowerCase();
	if (app && app !== "word") return true;

	for (const paramName of ["file", "name", "filename", "sourcedoc", "id"]) {
		const val = (parsed.searchParams.get(paramName) ?? "").trim();
		if (val && NON_WORD_OFFICE_EXT_RE.test(val)) return true;
	}
	return false;
}

/**
 * True only for Word for the Web / Office Online document URLs:
 * - `https://word.cloud.microsoft/*`
 * - `https://onedrive.live.com/edit*` (Word documents; excludes Excel/PowerPoint)
 * - `https://*.officeapps.live.com/we/*` (Word Online editor frame)
 * - `https://*.sharepoint.com/*` Word document routes (`/:w:/`, `Doc.aspx`, `WopiFrame.aspx`, `.docx`/`.doc`)
 *
 * Rejects Excel, PowerPoint, OneNote, plain SharePoint sites/lists, and all other hosts.
 */
export function isWordOnlineDocumentUrl(url: string): boolean {
	if (typeof url !== "string" || !url.trim()) return false;
	let parsed: URL;
	try {
		parsed = new URL(url.trim());
	} catch {
		return false;
	}
	if (parsed.protocol !== "https:") return false;

	const host = parsed.hostname.toLowerCase();
	const pathname = parsed.pathname;
	const pathLower = pathname.toLowerCase();

	if (host === "word.cloud.microsoft") {
		return true;
	}

	if (host === "onedrive.live.com") {
		if (!/^\/edit(?:$|[./])/i.test(pathname)) return false;
		if (hasConflictingOfficeParam(parsed)) return false;
		return true;
	}

	if (host.endsWith(".officeapps.live.com") && host.length > ".officeapps.live.com".length) {
		return pathLower.startsWith("/we/");
	}

	if (host.endsWith(".sharepoint.com") && host.length > ".sharepoint.com".length) {
		if (/\/:[xpobvif]:\//i.test(pathname)) return false;
		if (NON_WORD_OFFICE_EXT_RE.test(pathname)) return false;
		if (hasConflictingOfficeParam(parsed)) return false;

		if (/\/:w:\//i.test(pathname)) return true;
		if (WORD_DOC_EXT_RE.test(pathname)) return true;
		if (/(?:^|\/)(?:doc|wopiframe2?)\.aspx$/i.test(pathname)) {
			const fileParam = (parsed.searchParams.get("file") ?? "").trim();
			if (fileParam && !WORD_DOC_EXT_RE.test(fileParam)) return false;
			return true;
		}
		return false;
	}

	return false;
}

/**
 * True for supported web document editors only: Google Docs and Word for the Web / Office Online.
 */
export function isSupportedWebEditorUrl(url: string): boolean {
	return isGoogleDocsDocumentUrl(url) || isWordOnlineDocumentUrl(url);
}

/**
 * Guard against duplicate sidebars across frames:
 * - Always mount in the top frame when `isSupportedWebEditorUrl(url)` is true.
 * - In subframes, mount ONLY inside `*.officeapps.live.com/we/*wordeditorframe.aspx*`
 *   when the embedding top frame (`referrer`) did not already match a supported web editor URL.
 */
export function shouldMountInCurrentFrame(
	url: string,
	isTopFrame: boolean,
	referrer = "",
): boolean {
	if (!isSupportedWebEditorUrl(url)) return false;
	if (isTopFrame) return true;

	let parsed: URL;
	try {
		parsed = new URL(url.trim());
	} catch {
		return false;
	}
	const host = parsed.hostname.toLowerCase();
	const pathLower = parsed.pathname.toLowerCase();
	const isWordEditorFrame =
		host.endsWith(".officeapps.live.com") &&
		host.length > ".officeapps.live.com".length &&
		pathLower.startsWith("/we/") &&
		pathLower.includes("wordeditorframe.aspx");
	if (!isWordEditorFrame) return false;

	if (referrer && isSupportedWebEditorUrl(referrer)) {
		return false;
	}
	return true;
}

/**
 * Convert citation or document HTML into readable plain text for `text/plain` clipboard writes.
 */
export function htmlToPlainText(html: string): string {
	if (!html) return "";
	return decodeHtmlEntitiesBasic(
		html
			.replace(/<br\s*\/?>/gi, "\n")
			.replace(/<\/(?:p|div|li|tr|h[1-6])>/gi, "\n")
			.replace(/<[^>]+>/g, ""),
	)
		.replace(/\n{3,}/g, "\n\n")
		.trim();
}

// ---------------------------------------------------------------------------
// Built-in Local Citation Formatter (Native Host & Browser WASM fallback)
// ---------------------------------------------------------------------------

export interface BuiltinCiteStyle {
	id: string;
	title: string;
	category: "author-date" | "numeric";
}

export const BUILTIN_CITE_STYLES: readonly BuiltinCiteStyle[] = [
	{ id: "apa", title: "APA 7th edition", category: "author-date" },
	{ id: "vancouver", title: "Vancouver", category: "numeric" },
	{ id: "ieee", title: "IEEE", category: "numeric" },
	{ id: "chicago-author-date", title: "Chicago (Author-Date)", category: "author-date" },
	{ id: "harvard-cite-them-right", title: "Harvard", category: "author-date" },
	{ id: "nature", title: "Nature", category: "numeric" },
	{ id: "modern-language-association", title: "MLA 9th edition", category: "author-date" },
];

export type CitePreviewRefType =
	| "journalArticle"
	| "book"
	| "bookSection"
	| "webpage"
	| "conferencePaper"
	| "thesis"
	| "all";

/**
 * Two realistic sample academic articles used for live citation & bibliography
 * previews in Extension Options (compatible with both Zinc Desktop's inline
 * `/api/cite/document` `items` array and `formatCitationDocumentLocal`).
 */
export const PREVIEW_SAMPLE_ITEMS: readonly LocalCiteItemRecord[] = [
	{
		key: "ZINC_PREVIEW_1",
		id: "ZINC_PREVIEW_1",
		itemType: "journalArticle",
		title: "Normothermic machine perfusion for donor organ preservation: a randomized controlled trial",
		creators: [
			{ creatorType: "author", firstName: "Alice", lastName: "Smith" },
			{ creatorType: "author", firstName: "Rohan", lastName: "Patel" },
			{ creatorType: "author", firstName: "Lin", lastName: "Chen" },
		],
		date: "2020",
		year: 2020,
		publicationTitle: "The Lancet",
		volume: "395",
		issue: "10224",
		pages: "412-420",
		DOI: "10.1016/S0140-6736(20)30123-4",
	},
	{
		key: "ZINC_PREVIEW_2",
		id: "ZINC_PREVIEW_2",
		itemType: "journalArticle",
		title: "Long-term outcomes of adaptive clinical trial designs in acute medicine",
		creators: [{ creatorType: "author", firstName: "Benjamin", lastName: "Jones" }],
		date: "2021",
		year: 2021,
		publicationTitle: "New England Journal of Medicine",
		volume: "384",
		issue: "12",
		pages: "1105-1114",
		DOI: "10.1056/NEJMoa2031412",
	},
];

const PREVIEW_SAMPLE_BOOK: LocalCiteItemRecord = {
	key: "ZINC_PREVIEW_BOOK",
	id: "ZINC_PREVIEW_BOOK",
	itemType: "book",
	title: "Principles of Evidence-Based Medicine",
	creators: [
		{ creatorType: "author", firstName: "Sarah", lastName: "Williams" },
		{ creatorType: "author", firstName: "David", lastName: "Chen" },
	],
	date: "2022",
	year: 2022,
	edition: "3rd ed.",
	publisher: "Oxford University Press",
	place: "Oxford",
	ISBN: "978-0-19-884210-1",
};

const PREVIEW_SAMPLE_CHAPTER: LocalCiteItemRecord = {
	key: "ZINC_PREVIEW_CHAPTER",
	id: "ZINC_PREVIEW_CHAPTER",
	itemType: "bookSection",
	title: "Adaptive randomization in multi-center clinical trials",
	creators: [
		{ creatorType: "author", firstName: "Elena", lastName: "Morales" },
		{ creatorType: "editor", firstName: "Hannah", lastName: "Brooks" },
		{ creatorType: "editor", firstName: "Thomas", lastName: "Reed" },
	],
	bookTitle: "Handbook of Clinical Research Methods",
	date: "2023",
	year: 2023,
	publisher: "Cambridge University Press",
	place: "Cambridge",
	pages: "145-172",
};

const PREVIEW_SAMPLE_WEBPAGE: LocalCiteItemRecord = {
	key: "ZINC_PREVIEW_WEBPAGE",
	id: "ZINC_PREVIEW_WEBPAGE",
	itemType: "webpage",
	title: "CONSORT 2025 statement: updated guidelines for reporting parallel group randomised trials",
	creators: [{ creatorType: "author", name: "World Health Organization" }],
	websiteTitle: "WHO Clinical Trials Registry",
	date: "2025-02-14",
	year: 2025,
	url: "https://www.who.int/clinical-trials/consort-2025",
	accessDate: "2026-03-10",
};

const PREVIEW_SAMPLE_CONFERENCE: LocalCiteItemRecord = {
	key: "ZINC_PREVIEW_CONF",
	id: "ZINC_PREVIEW_CONF",
	itemType: "conferencePaper",
	title: "Real-time citation graph indexing in WebAssembly",
	creators: [
		{ creatorType: "author", firstName: "Priya", lastName: "Nair" },
		{ creatorType: "author", firstName: "Lucas", lastName: "Weber" },
	],
	proceedingsTitle: "Proceedings of the ACM Symposium on Document Engineering",
	conferenceName: "DocEng 2024",
	date: "2024",
	year: 2024,
	publisher: "ACM",
	place: "San Jose, CA",
	pages: "88-97",
	DOI: "10.1145/3685650.3685662",
};

const PREVIEW_SAMPLE_THESIS: LocalCiteItemRecord = {
	key: "ZINC_PREVIEW_THESIS",
	id: "ZINC_PREVIEW_THESIS",
	itemType: "thesis",
	title: "Machine perfusion biomarkers for early allograft viability assessment",
	creators: [{ creatorType: "author", firstName: "Claire", lastName: "Henderson" }],
	thesisType: "PhD thesis",
	university: "University of Cambridge",
	place: "Cambridge",
	date: "2024",
	year: 2024,
};

export const PREVIEW_SAMPLE_ITEMS_BY_TYPE: Readonly<
	Record<CitePreviewRefType, readonly LocalCiteItemRecord[]>
> = {
	journalArticle: PREVIEW_SAMPLE_ITEMS,
	book: [PREVIEW_SAMPLE_BOOK],
	bookSection: [PREVIEW_SAMPLE_CHAPTER],
	webpage: [PREVIEW_SAMPLE_WEBPAGE],
	conferencePaper: [PREVIEW_SAMPLE_CONFERENCE],
	thesis: [PREVIEW_SAMPLE_THESIS],
	all: [
		PREVIEW_SAMPLE_ITEMS[0]!,
		PREVIEW_SAMPLE_BOOK,
		PREVIEW_SAMPLE_CHAPTER,
		PREVIEW_SAMPLE_WEBPAGE,
	],
};

export const PREVIEW_SAMPLE_CLUSTERS: readonly LocalCiteClusterInput[] = [
	{
		id: "preview0",
		items: [{ key: "ZINC_PREVIEW_1" }, { key: "ZINC_PREVIEW_2" }],
	},
];

export function normalizePreviewRefType(raw?: unknown): CitePreviewRefType {
	if (
		raw === "journalArticle" ||
		raw === "book" ||
		raw === "bookSection" ||
		raw === "webpage" ||
		raw === "conferencePaper" ||
		raw === "thesis" ||
		raw === "all"
	) {
		return raw;
	}
	return "journalArticle";
}

export function getPreviewSampleItems(refType?: CitePreviewRefType): LocalCiteItemRecord[] {
	const resolved = normalizePreviewRefType(refType);
	return PREVIEW_SAMPLE_ITEMS_BY_TYPE[resolved].map((item) => ({ ...item }));
}

export function getPreviewSampleClusters(refType?: CitePreviewRefType): LocalCiteClusterInput[] {
	const items = getPreviewSampleItems(refType);
	return [
		{
			id: "preview0",
			items: items
				.map((item) => String(item.key ?? item.id ?? "").trim())
				.filter(Boolean)
				.map((key) => ({ key })),
		},
	];
}

/**
 * Zero-latency local citation & bibliography preview rendered with the built-in
 * sample academic items when Zinc Desktop is offline or running in Host / Web-Only mode.
 */
export function formatCitationPreviewLocal(
	style: string,
	locale?: string,
	refType?: CitePreviewRefType,
): LocalCiteDocumentResult {
	const sampleItems = getPreviewSampleItems(refType);
	const itemsByKey = new Map<string, LocalCiteItemRecord>();
	for (const item of sampleItems) {
		if (item.key) itemsByKey.set(item.key, item);
	}
	return formatCitationDocumentLocal(itemsByKey, {
		style: (style || "apa").trim() || "apa",
		...(locale ? { locale } : {}),
		format: "html",
		wantBibliography: true,
		clusters: getPreviewSampleClusters(refType),
	});
}

export interface LocalCiteCreatorInput {
	creatorType?: string;
	firstName?: string;
	lastName?: string;
	name?: string;
}

export interface LocalCiteItemRecord {
	key?: string;
	itemType?: string;
	title?: string;
	creators?: Array<LocalCiteCreatorInput | string> | string;
	creatorsSummary?: string;
	date?: string;
	year?: string | number | null;
	publicationTitle?: string;
	publication?: string;
	bookTitle?: string;
	websiteTitle?: string;
	proceedingsTitle?: string;
	conferenceName?: string;
	edition?: string;
	university?: string;
	thesisType?: string;
	accessDate?: string;
	ISBN?: string;
	volume?: string | number;
	issue?: string | number;
	pages?: string;
	DOI?: string;
	doi?: string;
	publisher?: string;
	place?: string;
	url?: string;
	citekey?: string;
	data?: Record<string, unknown>;
	[key: string]: unknown;
}

export interface LocalCiteClusterInput {
	id?: string;
	items: Array<GdocsCiteItem & { "suppress-author"?: boolean; "author-only"?: boolean }>;
	noteIndex?: number;
	unsorted?: boolean;
}

export interface LocalCiteDocumentInput {
	style: string;
	locale?: string;
	format?: "html" | "text";
	wantBibliography?: boolean;
	citations?: Array<LocalCiteClusterInput | GdocsCiteItem[]>;
	clusters?: Array<LocalCiteClusterInput | GdocsCiteItem[]>;
	itemKeys?: string[];
}

export interface LocalCiteDocumentResult {
	citations: string[];
	bibliography: string;
	style: string;
	engine: string;
	citationCount: number;
}

type LocalStyleKind = "apa" | "vancouver" | "ieee" | "chicago" | "harvard" | "nature" | "mla";

interface ParsedCreator {
	family: string;
	given: string;
	literal?: string;
}

interface NormalizedCiteMeta {
	key: string;
	itemType: string;
	title: string;
	creators: ParsedCreator[];
	editors: ParsedCreator[];
	year: string;
	publication: string;
	bookTitle: string;
	proceedingsTitle: string;
	websiteTitle: string;
	edition: string;
	volume: string;
	issue: string;
	pages: string;
	doi: string;
	publisher: string;
	place: string;
	university: string;
	thesisType: string;
	accessDate: string;
	url: string;
}

function escapeHtmlText(value: string): string {
	return value
		.replace(/&/g, "&amp;")
		.replace(/</g, "&lt;")
		.replace(/>/g, "&gt;")
		.replace(/"/g, "&quot;");
}

function resolveStyleKind(rawStyle: string): LocalStyleKind {
	const s = (rawStyle || "apa").trim().toLowerCase();
	if (s === "vancouver" || s.includes("vancouver")) return "vancouver";
	if (s === "ieee" || s.includes("ieee")) return "ieee";
	if (s === "nature" || s.includes("nature")) return "nature";
	if (s.includes("chicago")) return "chicago";
	if (s.includes("harvard")) return "harvard";
	if (s === "mla" || s.includes("modern-language-association") || s.includes("mla")) return "mla";
	return "apa";
}

function isNumericStyleKind(kind: LocalStyleKind): boolean {
	return kind === "vancouver" || kind === "ieee" || kind === "nature";
}

function parseSingleCreatorString(raw: string): ParsedCreator | null {
	const trimmed = raw.trim();
	if (!trimmed) return null;
	if (trimmed.includes(",")) {
		const [last, ...rest] = trimmed.split(",");
		const family = (last ?? "").trim();
		const given = rest.join(",").trim();
		if (family) return { family, given };
	}
	const parts = trimmed.split(/\s+/).filter(Boolean);
	if (parts.length >= 2) {
		const family = parts.pop()!;
		return { family, given: parts.join(" ") };
	}
	return { family: trimmed, given: "", literal: trimmed };
}

function parseCreatorObjects(objs: readonly LocalCiteCreatorInput[]): ParsedCreator[] {
	const parsed: ParsedCreator[] = [];
	for (const c of objs) {
		if (typeof c.lastName === "string" && c.lastName.trim()) {
			parsed.push({
				family: c.lastName.trim(),
				given: typeof c.firstName === "string" ? c.firstName.trim() : "",
			});
		} else if (typeof c.name === "string" && c.name.trim()) {
			const trimmed = c.name.trim();
			parsed.push({ family: trimmed, given: "", literal: trimmed });
		}
	}
	return parsed;
}

function parseEditorsFromRecord(data: Record<string, unknown>): ParsedCreator[] {
	const rawCreators = data.creators;
	if (!Array.isArray(rawCreators) || rawCreators.length === 0) return [];
	const editors: LocalCiteCreatorInput[] = [];
	for (const entry of rawCreators) {
		if (entry && typeof entry === "object") {
			const obj = entry as LocalCiteCreatorInput;
			if (obj.creatorType === "editor") editors.push(obj);
		}
	}
	return parseCreatorObjects(editors);
}

function parseCreatorsFromRecord(data: Record<string, unknown>): ParsedCreator[] {
	const rawCreators = data.creators;
	if (Array.isArray(rawCreators) && rawCreators.length > 0) {
		const objs: LocalCiteCreatorInput[] = [];
		const strings: string[] = [];
		for (const entry of rawCreators) {
			if (typeof entry === "string") {
				if (entry.trim()) strings.push(entry.trim());
			} else if (entry && typeof entry === "object") {
				objs.push(entry as LocalCiteCreatorInput);
			}
		}
		if (objs.length > 0) {
			const authors = objs.filter((c) => !c.creatorType || c.creatorType === "author");
			const editors = objs.filter((c) => c.creatorType === "editor");
			const chosen = authors.length > 0 ? authors : editors.length > 0 ? editors : objs;
			const parsed = parseCreatorObjects(chosen);
			if (parsed.length > 0) return parsed;
		}
		if (strings.length > 0) {
			return strings
				.map(parseSingleCreatorString)
				.filter((c): c is ParsedCreator => c !== null);
		}
	}

	const summary =
		typeof rawCreators === "string" && rawCreators.trim()
			? rawCreators.trim()
			: typeof data.creatorsSummary === "string" && data.creatorsSummary.trim()
				? data.creatorsSummary.trim()
				: "";
	if (!summary) return [];

	const cleaned = summary.replace(/\s+et\s+al\.?$/i, "").trim();
	const parts = cleaned.includes(";")
		? cleaned.split(";")
		: cleaned.split(/\s+(?:and|&)\s+/i);
	return parts.map(parseSingleCreatorString).filter((c): c is ParsedCreator => c !== null);
}

function extractYearString(data: Record<string, unknown>): string {
	const rawYear = data.year;
	if (typeof rawYear === "number" && Number.isFinite(rawYear) && rawYear > 0) {
		return String(Math.trunc(rawYear));
	}
	if (typeof rawYear === "string") {
		const m = /\b(\d{4})\b/.exec(rawYear.trim());
		if (m) return m[1]!;
	}
	if (typeof data.date === "string") {
		const m = /\b(\d{4})\b/.exec(data.date);
		if (m) return m[1]!;
	}
	return "";
}

function strField(data: Record<string, unknown>, ...keys: string[]): string {
	for (const k of keys) {
		const v = data[k];
		if (typeof v === "string" && v.trim()) return v.trim();
		if (typeof v === "number" && Number.isFinite(v)) return String(v);
	}
	return "";
}

function normalizeLocalItem(key: string, record?: LocalCiteItemRecord): NormalizedCiteMeta {
	const root = record && typeof record === "object" ? record : {};
	const inner =
		root.data && typeof root.data === "object"
			? { ...root, ...(root.data as Record<string, unknown>) }
			: (root as Record<string, unknown>);
	const resolvedKey = strField(inner, "key") || key;
	return {
		key: resolvedKey,
		itemType: strField(inner, "itemType") || "document",
		title: strField(inner, "title") || resolvedKey,
		creators: parseCreatorsFromRecord(inner),
		editors: parseEditorsFromRecord(inner),
		year: extractYearString(inner),
		publication: strField(
			inner,
			"publicationTitle",
			"publication",
			"bookTitle",
			"proceedingsTitle",
			"websiteTitle",
		),
		bookTitle: strField(inner, "bookTitle"),
		proceedingsTitle: strField(inner, "proceedingsTitle", "conferenceName"),
		websiteTitle: strField(inner, "websiteTitle"),
		edition: strField(inner, "edition"),
		volume: strField(inner, "volume"),
		issue: strField(inner, "issue"),
		pages: strField(inner, "pages"),
		doi: strField(inner, "DOI", "doi").replace(/^https?:\/\/(?:dx\.)?doi\.org\//i, ""),
		publisher: strField(inner, "publisher"),
		place: strField(inner, "place"),
		university: strField(inner, "university", "institution"),
		thesisType: strField(inner, "thesisType", "type"),
		accessDate: strField(inner, "accessDate"),
		url: strField(inner, "url"),
	};
}

function givenToInitials(given: string, dotted: boolean, spaced: boolean): string {
	const tokens = given
		.replace(/\./g, " ")
		.split(/[\s-]+/)
		.filter(Boolean);
	if (tokens.length === 0) return "";
	const chars = tokens.map((t) => `${t[0]!.toUpperCase()}${dotted ? "." : ""}`);
	return chars.join(spaced ? " " : "");
}

function formatInlineAuthors(
	meta: NormalizedCiteMeta,
	kind: LocalStyleKind,
	isHtml: boolean,
): string {
	const esc = (s: string) => (isHtml ? escapeHtmlText(s) : s);
	if (meta.creators.length === 0) {
		const shortTitle = meta.title.length > 32 ? `${meta.title.slice(0, 31).trimEnd()}…` : meta.title;
		return esc(shortTitle);
	}
	const c0 = meta.creators[0]!;
	if (meta.creators.length === 1) {
		return esc(c0.family);
	}
	if (meta.creators.length === 2) {
		const c1 = meta.creators[1]!;
		const conj = kind === "apa" ? (isHtml ? " &amp; " : " & ") : " and ";
		return `${esc(c0.family)}${conj}${esc(c1.family)}`;
	}
	const etAl = kind === "harvard" && isHtml ? "<i>et al.</i>" : "et al.";
	return `${esc(c0.family)} ${etAl}`;
}

function formatLocatorText(locator: string, label: string | undefined, kind: LocalStyleKind): string {
	const loc = locator.trim();
	if (!loc) return "";
	const normalizedLabel = (label ?? "page").trim().toLowerCase() || "page";
	if (normalizedLabel === "page") {
		if (kind === "chicago" || kind === "mla") return loc;
		const isRange = /[-–—,]/.test(loc);
		return `${isRange ? "pp." : "p."} ${loc}`;
	}
	const abbrMap: Record<string, string> = {
		chapter: "ch.",
		section: "sec.",
		figure: "fig.",
		table: "table",
		paragraph: "para.",
		line: "l.",
		volume: "vol.",
		note: "n.",
	};
	const prefix = abbrMap[normalizedLabel] ?? normalizedLabel;
	return `${prefix} ${loc}`;
}

function applyAffixes(body: string, prefix: string | undefined, suffix: string | undefined, isHtml: boolean): string {
	const esc = (s: string) => (isHtml ? escapeHtmlText(s) : s);
	let out = body;
	if (prefix && prefix.length > 0) {
		const p = esc(prefix);
		const needsSpace = !/\s$/.test(prefix) && out.length > 0;
		out = `${p}${needsSpace ? " " : ""}${out}`;
	}
	if (suffix && suffix.length > 0) {
		const s = esc(suffix);
		const needsSpace = !/^[\s,.;:!?)]/.test(suffix) && out.length > 0;
		out = `${out}${needsSpace ? " " : ""}${s}`;
	}
	return out;
}

function compressNumericRanges(nums: number[], rangeSep: string, listSep: string): string {
	if (nums.length === 0) return "";
	const uniqueSorted = [...nums];
	const segments: string[] = [];
	let i = 0;
	while (i < uniqueSorted.length) {
		const start = uniqueSorted[i]!;
		let end = start;
		while (i + 1 < uniqueSorted.length && uniqueSorted[i + 1] === end + 1) {
			end = uniqueSorted[++i]!;
		}
		if (end - start >= 2) {
			segments.push(`${start}${rangeSep}${end}`);
		} else if (end - start === 1) {
			segments.push(String(start), String(end));
		} else {
			segments.push(String(start));
		}
		i++;
	}
	return segments.join(listSep);
}

function formatBibAuthorsApa(creators: ParsedCreator[], isHtml: boolean): string {
	const esc = (s: string) => (isHtml ? escapeHtmlText(s) : s);
	if (creators.length === 0) return "";
	const formatted = creators.map((c) => {
		if (c.literal && !c.given) return esc(c.literal);
		const init = givenToInitials(c.given, true, true);
		return init ? `${esc(c.family)}, ${esc(init)}` : esc(c.family);
	});
	if (formatted.length === 1) return formatted[0]!;
	const amp = isHtml ? "&amp;" : "&";
	if (formatted.length <= 20) {
		return `${formatted.slice(0, -1).join(", ")}, ${amp} ${formatted[formatted.length - 1]}`;
	}
	return `${formatted.slice(0, 19).join(", ")}, … ${formatted[formatted.length - 1]}`;
}

function formatBibAuthorsVancouver(creators: ParsedCreator[], isHtml: boolean): string {
	const esc = (s: string) => (isHtml ? escapeHtmlText(s) : s);
	if (creators.length === 0) return "";
	const list = creators.slice(0, 6).map((c) => {
		if (c.literal && !c.given) return esc(c.literal);
		const init = givenToInitials(c.given, false, false);
		return init ? `${esc(c.family)} ${esc(init)}` : esc(c.family);
	});
	if (creators.length > 6) list.push("et al.");
	return list.join(", ");
}

function formatBibAuthorsIeee(creators: ParsedCreator[], isHtml: boolean): string {
	const esc = (s: string) => (isHtml ? escapeHtmlText(s) : s);
	if (creators.length === 0) return "";
	const list = creators.map((c) => {
		if (c.literal && !c.given) return esc(c.literal);
		const init = givenToInitials(c.given, true, true);
		return init ? `${esc(init)} ${esc(c.family)}` : esc(c.family);
	});
	if (list.length === 1) return list[0]!;
	if (list.length === 2) return `${list[0]} and ${list[1]}`;
	return `${list.slice(0, -1).join(", ")}, and ${list[list.length - 1]}`;
}

function formatBibAuthorsFull(creators: ParsedCreator[], isHtml: boolean): string {
	const esc = (s: string) => (isHtml ? escapeHtmlText(s) : s);
	if (creators.length === 0) return "";
	const first = creators[0]!;
	const firstStr =
		first.literal && !first.given
			? esc(first.literal)
			: first.given
				? `${esc(first.family)}, ${esc(first.given)}`
				: esc(first.family);
	if (creators.length === 1) return firstStr;
	const rest = creators.slice(1).map((c) => {
		if (c.literal && !c.given) return esc(c.literal);
		return c.given ? `${esc(c.given)} ${esc(c.family)}` : esc(c.family);
	});
	if (rest.length === 1) return `${firstStr}, and ${rest[0]}`;
	return `${firstStr}, ${rest.slice(0, -1).join(", ")}, and ${rest[rest.length - 1]}`;
}

function formatEditorsApa(editors: ParsedCreator[], isHtml: boolean): string {
	const esc = (s: string) => (isHtml ? escapeHtmlText(s) : s);
	if (editors.length === 0) return "";
	const names = editors.map((c) => {
		if (c.literal && !c.given) return esc(c.literal);
		const init = givenToInitials(c.given, true, true);
		return init ? `${esc(init)} ${esc(c.family)}` : esc(c.family);
	});
	const amp = isHtml ? "&amp;" : "&";
	const joined =
		names.length === 1
			? names[0]!
			: names.length === 2
				? `${names[0]} ${amp} ${names[1]}`
				: `${names.slice(0, -1).join(", ")}, ${amp} ${names[names.length - 1]}`;
	return `${joined} (${editors.length === 1 ? "Ed." : "Eds."})`;
}

function formatBibEntry(
	meta: NormalizedCiteMeta,
	displayYear: string,
	num: number,
	kind: LocalStyleKind,
	isHtml: boolean,
): string {
	const esc = (s: string) => (isHtml ? escapeHtmlText(s) : s);
	const ital = (s: string) => (isHtml ? `<i>${esc(s)}</i>` : s);
	const bold = (s: string) => (isHtml ? `<b>${esc(s)}</b>` : s);
	const title = esc(meta.title);
	const pub = meta.publication;
	const year = esc(displayYear || "n.d.");
	const pages = esc(meta.pages);
	const vol = esc(meta.volume);
	const issue = esc(meta.issue);
	const doiUrl = meta.doi ? `https://doi.org/${esc(meta.doi)}` : "";
	const itemType = meta.itemType.toLowerCase();

	// Non-journal item types: book, bookSection, webpage, conferencePaper, thesis
	if (
		itemType === "book" ||
		itemType === "booksection" ||
		itemType === "webpage" ||
		itemType === "conferencepaper" ||
		itemType === "thesis"
	) {
		const authors =
			kind === "vancouver"
				? formatBibAuthorsVancouver(meta.creators, isHtml)
				: kind === "ieee"
					? formatBibAuthorsIeee(meta.creators, isHtml)
					: kind === "chicago" || kind === "mla"
						? formatBibAuthorsFull(meta.creators, isHtml)
						: kind === "harvard"
							? formatBibAuthorsApa(meta.creators, isHtml).replace(
									isHtml ? ", &amp; " : ", & ",
									" and ",
								)
							: formatBibAuthorsApa(meta.creators, isHtml);

		const prefix =
			kind === "vancouver" || kind === "nature"
				? `${num}. `
				: kind === "ieee"
					? `[${num}] `
					: "";

		const placePub = [meta.place ? esc(meta.place) : "", meta.publisher ? esc(meta.publisher) : ""]
			.filter(Boolean)
			.join(": ");

		if (itemType === "book") {
			const ed = meta.edition ? esc(meta.edition) : "";
			if (kind === "vancouver") {
				const parts: string[] = [];
				if (authors) parts.push(`${authors}.`);
				parts.push(`${title}.${ed ? ` ${ed}.` : ""}`);
				const pubYear = [placePub, displayYear ? esc(displayYear) : ""].filter(Boolean).join("; ");
				if (pubYear) parts.push(`${pubYear}.`);
				return `${prefix}${parts.join(" ")}`;
			}
			if (kind === "ieee") {
				const parts: string[] = [];
				if (authors) parts.push(`${authors},`);
				parts.push(`${ital(meta.title)}${ed ? `, ${ed}` : ""}.`);
				const pubYear = [placePub, displayYear ? esc(displayYear) : ""].filter(Boolean).join(", ");
				if (pubYear) parts.push(`${pubYear}.`);
				return `${prefix}${parts.join(" ")}`;
			}
			const parts: string[] = [];
			if (authors) parts.push(kind === "chicago" || kind === "mla" ? `${authors}.` : authors);
			if (kind === "apa" || kind === "harvard") parts.push(`(${year}).`);
			else if (kind === "chicago") parts.push(`${year}.`);
			parts.push(`${ital(meta.title)}${ed ? ` (${ed})` : ""}.`);
			if (meta.publisher) {
				parts.push(`${kind === "apa" ? esc(meta.publisher) : placePub || esc(meta.publisher)}.`);
			}
			if (kind === "mla" && displayYear) parts.push(`${esc(displayYear)}.`);
			if (kind === "nature" && displayYear) parts.push(`(${esc(displayYear)}).`);
			return `${prefix}${parts.join(" ")}`;
		}

		if (itemType === "booksection") {
			const bookTitle = meta.bookTitle || meta.publication;
			if (kind === "vancouver") {
				const eds = formatBibAuthorsVancouver(meta.editors, isHtml);
				const parts: string[] = [];
				if (authors) parts.push(`${authors}.`);
				parts.push(`${title}.`);
				const inBook = [
					eds ? `In: ${eds}, ${meta.editors.length === 1 ? "editor" : "editors"}.` : "In:",
					bookTitle ? `${esc(bookTitle)}.` : "",
				]
					.filter(Boolean)
					.join(" ");
				if (inBook) parts.push(inBook);
				const tail = [placePub, displayYear ? esc(displayYear) : ""].filter(Boolean).join("; ");
				if (tail) parts.push(`${tail}.${pages ? ` p. ${pages}.` : ""}`);
				return `${prefix}${parts.join(" ")}`;
			}
			const eds = formatEditorsApa(meta.editors, isHtml);
			const parts: string[] = [];
			if (authors) parts.push(kind === "chicago" || kind === "mla" ? `${authors}.` : authors);
			if (kind === "apa" || kind === "harvard") parts.push(`(${year}).`);
			else if (kind === "chicago") parts.push(`${year}.`);
			parts.push(kind === "ieee" || kind === "chicago" || kind === "mla" ? `"${title}."` : `${title}.`);
			const inParts: string[] = ["In"];
			if (eds) inParts.push(`${eds},`);
			if (bookTitle) inParts.push(`${ital(bookTitle)}${pages ? ` (pp. ${pages})` : ""}.`);
			parts.push(inParts.join(" "));
			if (meta.publisher) {
				parts.push(`${kind === "apa" ? esc(meta.publisher) : placePub || esc(meta.publisher)}.`);
			}
			if ((kind === "ieee" || kind === "mla" || kind === "nature") && displayYear) {
				parts.push(`${esc(displayYear)}.`);
			}
			return `${prefix}${parts.join(" ")}`;
		}

		if (itemType === "webpage") {
			const site = meta.websiteTitle || meta.publication;
			const parts: string[] = [];
			if (authors) parts.push(kind === "vancouver" || kind === "chicago" || kind === "mla" ? `${authors}.` : authors);
			if (kind === "apa" || kind === "harvard") parts.push(`(${year}).`);
			else if (kind === "chicago") parts.push(`${year}.`);
			parts.push(kind === "apa" ? `${ital(meta.title)}.` : `${title}.`);
			if (site) parts.push(kind === "vancouver" ? `${esc(site)} [Internet].` : `${ital(site)}.`);
			if (kind === "vancouver" && displayYear) parts.push(`${esc(displayYear)}`);
			if (meta.accessDate) {
				if (kind === "apa") {
					parts.push(`Retrieved ${esc(meta.accessDate)}, from ${esc(meta.url)}`);
				} else {
					parts.push(`Available at: ${esc(meta.url)} (Accessed: ${esc(meta.accessDate)}).`);
				}
			} else if (meta.url) {
				parts.push(esc(meta.url));
			}
			return `${prefix}${parts.join(" ")}`;
		}

		if (itemType === "conferencepaper") {
			const proc = meta.proceedingsTitle || meta.publication;
			const parts: string[] = [];
			if (authors) parts.push(kind === "ieee" ? `${authors},` : kind === "vancouver" || kind === "chicago" || kind === "mla" ? `${authors}.` : authors);
			if (kind === "apa" || kind === "harvard") parts.push(`(${year}).`);
			else if (kind === "chicago") parts.push(`${year}.`);
			parts.push(kind === "ieee" ? `"${title},"` : `${title}.`);
			if (proc) {
				parts.push(
					kind === "vancouver"
						? `In: ${esc(proc)}.`
						: `In ${ital(proc)}${pages ? ` (pp. ${pages})` : ""}.`,
				);
			}
			if (placePub) parts.push(`${placePub}${kind === "vancouver" && displayYear ? `; ${esc(displayYear)}` : ""}.`);
			if (kind === "vancouver" && pages) parts.push(`p. ${pages}.`);
			if ((kind === "ieee" || kind === "mla" || kind === "nature") && displayYear) {
				parts.push(`${esc(displayYear)}.`);
			}
			if (doiUrl) parts.push(kind === "vancouver" ? `doi:${esc(meta.doi)}` : doiUrl);
			return `${prefix}${parts.join(" ")}`;
		}

		// thesis
		const thesisKind = meta.thesisType || "Thesis";
		const uni = meta.university || meta.publisher;
		const parts: string[] = [];
		if (authors) parts.push(kind === "vancouver" || kind === "chicago" || kind === "mla" ? `${authors}.` : authors);
		if (kind === "apa" || kind === "harvard") parts.push(`(${year}).`);
		else if (kind === "chicago") parts.push(`${year}.`);
		if (kind === "apa") {
			const bracket = [esc(thesisKind), uni ? esc(uni) : ""].filter(Boolean).join(", ");
			parts.push(`${ital(meta.title)} [${bracket}].`);
		} else if (kind === "vancouver") {
			parts.push(`${title} [${esc(thesisKind)}].`);
			const loc = [meta.place ? esc(meta.place) : "", uni ? esc(uni) : ""].filter(Boolean).join(": ");
			if (loc) parts.push(`${loc}; ${esc(year)}.`);
		} else {
			parts.push(`${ital(meta.title)}.`);
			parts.push(`${esc(thesisKind)}${uni ? `, ${esc(uni)}` : ""}${meta.place ? `, ${esc(meta.place)}` : ""}.`);
			if (kind === "ieee" || kind === "mla" || kind === "nature") parts.push(`${esc(year)}.`);
		}
		return `${prefix}${parts.join(" ")}`;
	}

	if (kind === "vancouver") {
		const authors = formatBibAuthorsVancouver(meta.creators, isHtml);
		const parts: string[] = [];
		if (authors) parts.push(`${authors}.`);
		parts.push(`${title}.`);
		if (pub) parts.push(`${esc(pub)}.`);
		const dateLoc = [
			displayYear ? `${esc(displayYear)}` : "",
			vol ? `;${vol}${issue ? `(${issue})` : ""}` : "",
			pages ? `:${pages}` : "",
		].join("");
		if (dateLoc) parts.push(`${dateLoc}.`);
		if (doiUrl) parts.push(`doi:${esc(meta.doi)}`);
		return `${num}. ${parts.join(" ")}`;
	}

	if (kind === "ieee") {
		const authors = formatBibAuthorsIeee(meta.creators, isHtml);
		const parts: string[] = [];
		if (authors) parts.push(`${authors},`);
		parts.push(`"${title},"`);
		if (pub) parts.push(`${ital(pub)},`);
		if (vol) parts.push(`vol. ${vol},`);
		if (issue) parts.push(`no. ${issue},`);
		if (pages) parts.push(`pp. ${pages},`);
		if (displayYear) parts.push(`${esc(displayYear)}.`);
		else if (parts.length > 0) parts[parts.length - 1] = `${parts[parts.length - 1]!.replace(/,$/, "")}.`;
		return `[${num}] ${parts.join(" ")}`;
	}

	if (kind === "nature") {
		const authors = formatBibAuthorsApa(meta.creators, isHtml);
		const parts: string[] = [];
		if (authors) parts.push(authors);
		parts.push(`${title}.`);
		if (pub) {
			const volPart = vol ? ` ${bold(vol)}` : "";
			const pagesPart = pages ? `, ${pages}` : "";
			const yrPart = displayYear ? ` (${esc(displayYear)})` : "";
			parts.push(`${ital(pub)}${volPart}${pagesPart}${yrPart}.`);
		} else if (displayYear) {
			parts.push(`(${esc(displayYear)}).`);
		}
		return `${num}. ${parts.join(" ")}`;
	}

	if (kind === "chicago") {
		const authors = formatBibAuthorsFull(meta.creators, isHtml);
		const parts: string[] = [];
		if (authors) parts.push(`${authors}.`);
		parts.push(`${year}.`);
		parts.push(`"${title}."`);
		if (pub) {
			const loc = [
				vol ? ` ${vol}` : "",
				issue ? ` (${issue})` : "",
				pages ? `: ${pages}` : "",
			].join("");
			parts.push(`${ital(pub)}${loc}.`);
		}
		if (doiUrl) parts.push(doiUrl);
		return parts.join(" ");
	}

	if (kind === "harvard") {
		const authors = formatBibAuthorsApa(meta.creators, isHtml).replace(
			isHtml ? ", &amp; " : ", & ",
			" and ",
		);
		const parts: string[] = [];
		if (authors) parts.push(authors);
		parts.push(`(${year})`);
		parts.push(`'${title}',`);
		if (pub) {
			const loc = [
				vol ? `, ${vol}${issue ? `(${issue})` : ""}` : "",
				pages ? `, pp. ${pages}` : "",
			].join("");
			parts.push(`${ital(pub)}${loc}.`);
		}
		if (doiUrl) parts.push(`Available at: ${doiUrl}.`);
		return parts.join(" ");
	}

	if (kind === "mla") {
		const authors = formatBibAuthorsFull(meta.creators, isHtml);
		const parts: string[] = [];
		if (authors) parts.push(`${authors}.`);
		parts.push(`"${title}."`);
		const tail: string[] = [];
		if (pub) tail.push(ital(pub));
		if (vol) tail.push(`vol. ${vol}`);
		if (issue) tail.push(`no. ${issue}`);
		if (displayYear) tail.push(esc(displayYear));
		if (pages) tail.push(`pp. ${pages}`);
		if (tail.length > 0) parts.push(`${tail.join(", ")}.`);
		return parts.join(" ");
	}

	// Default: APA 7th edition
	const authors = formatBibAuthorsApa(meta.creators, isHtml);
	const parts: string[] = [];
	if (authors) parts.push(authors);
	parts.push(`(${year}).`);
	parts.push(`${title}.`);
	if (pub) {
		const volIssue = vol ? `, ${ital(vol)}${issue ? `(${issue})` : ""}` : "";
		const pagesPart = pages ? `, ${pages}` : "";
		parts.push(`${ital(pub)}${volIssue}${pagesPart}.`);
	}
	if (doiUrl) parts.push(doiUrl);
	return parts.join(" ");
}

/**
 * Deterministic pure-TypeScript local citation & bibliography formatter used when
 * the active backend is the Background Native Host (`zinc-host`) or Web-Only Browser
 * Library (`zn-core-wasm`) and does not mount `/api/cite/document`.
 *
 * Supports APA 7th, Vancouver, IEEE, Chicago (Author-Date), Harvard, Nature, and MLA 9th,
 * with numeric renumbering in document order, author-date disambiguation (`2020a`/`2020b`),
 * locators, prefix/suffix, suppressAuthor, authorOnly, and formatted bibliography output.
 */
export function formatCitationDocumentLocal(
	itemsByKey: Map<string, LocalCiteItemRecord> | Record<string, LocalCiteItemRecord>,
	payload: LocalCiteDocumentInput,
): LocalCiteDocumentResult {
	const style = (payload.style || "apa").trim() || "apa";
	const kind = resolveStyleKind(style);
	const isHtml = payload.format !== "text";
	const wantBibliography = payload.wantBibliography !== false;
	const rawClusters = payload.clusters ?? payload.citations ?? [];

	const lookupItem = (key: string): LocalCiteItemRecord | undefined => {
		if (itemsByKey instanceof Map) return itemsByKey.get(key);
		return itemsByKey[key];
	};

	interface NormalizedItemRef {
		key: string;
		locator?: string;
		label?: string;
		prefix?: string;
		suffix?: string;
		suppressAuthor: boolean;
		authorOnly: boolean;
	}

	const clusters: NormalizedItemRef[][] = rawClusters.map((raw) => {
		const rawItems = Array.isArray(raw) ? raw : Array.isArray(raw?.items) ? raw.items : [];
		const out: NormalizedItemRef[] = [];
		for (const entry of rawItems) {
			const e = entry as GdocsCiteItem & {
				"suppress-author"?: boolean;
				"author-only"?: boolean;
			};
			const key = String(e?.key ?? e?.id ?? "").trim();
			if (!key) continue;
			out.push({
				key,
				locator: typeof e.locator === "string" && e.locator.trim() ? e.locator.trim() : undefined,
				label: typeof e.label === "string" && e.label.trim() ? e.label.trim() : undefined,
				prefix: typeof e.prefix === "string" && e.prefix.length > 0 ? e.prefix : undefined,
				suffix: typeof e.suffix === "string" && e.suffix.length > 0 ? e.suffix : undefined,
				suppressAuthor: e.suppressAuthor === true || e["suppress-author"] === true,
				authorOnly: e.authorOnly === true || e["author-only"] === true,
			});
		}
		return out;
	});

	// Collect unique items in first-appearance order.
	const appearanceOrder: string[] = [];
	const numberByKey = new Map<string, number>();
	const metaByKey = new Map<string, NormalizedCiteMeta>();

	const registerKey = (key: string) => {
		if (!metaByKey.has(key)) {
			metaByKey.set(key, normalizeLocalItem(key, lookupItem(key)));
		}
		if (!numberByKey.has(key)) {
			appearanceOrder.push(key);
			numberByKey.set(key, appearanceOrder.length);
		}
	};

	for (const cluster of clusters) {
		for (const item of cluster) {
			registerKey(item.key);
		}
	}
	if (Array.isArray(payload.itemKeys)) {
		for (const key of payload.itemKeys) {
			const trimmed = String(key ?? "").trim();
			if (trimmed) registerKey(trimmed);
		}
	}

	// Sort bibliography order for author-date / MLA styles and compute disambiguation suffixes (2020a, 2020b).
	const authorSortKey = (meta: NormalizedCiteMeta): string => {
		const firstAuthor = meta.creators[0]?.family ?? meta.title;
		return `${firstAuthor.toLowerCase()}\u0000${meta.year || "9999"}\u0000${meta.title.toLowerCase()}\u0000${meta.key}`;
	};

	const sortedAuthorKeys = [...appearanceOrder].sort((a, b) =>
		authorSortKey(metaByKey.get(a)!).localeCompare(authorSortKey(metaByKey.get(b)!)),
	);

	const displayYearByKey = new Map<string, string>();
	for (const key of appearanceOrder) {
		displayYearByKey.set(key, metaByKey.get(key)!.year);
	}

	if (!isNumericStyleKind(kind) && kind !== "mla") {
		const groups = new Map<string, string[]>();
		for (const key of sortedAuthorKeys) {
			const meta = metaByKey.get(key)!;
			if (!meta.year) continue;
			const authorSig = formatInlineAuthors(meta, kind, false).toLowerCase();
			const sig = `${authorSig}\u0000${meta.year}`;
			const list = groups.get(sig) ?? [];
			list.push(key);
			groups.set(sig, list);
		}
		for (const keys of groups.values()) {
			if (keys.length > 1) {
				keys.forEach((k, idx) => {
					const suffix = String.fromCharCode(97 + (idx % 26));
					displayYearByKey.set(k, `${metaByKey.get(k)!.year}${suffix}`);
				});
			}
		}
	}

	// Format each citation cluster.
	const citations = clusters.map((cluster) => {
		if (cluster.length === 0) return "";

		if (isNumericStyleKind(kind)) {
			const hasDecorations = cluster.some(
				(it) => it.prefix || it.suffix || it.locator || it.suppressAuthor || it.authorOnly,
			);
			if (!hasDecorations) {
				const nums = cluster.map((it) => numberByKey.get(it.key) ?? 0).filter((n) => n > 0);
				if (kind === "nature") {
					const inner = compressNumericRanges(nums, "–", ",");
					return isHtml ? `<sup>${inner}</sup>` : inner;
				}
				const inner = compressNumericRanges(nums, "–", ", ");
				return kind === "ieee" ? `[${inner}]` : `(${inner})`;
			}
			const parts = cluster.map((it) => {
				const meta = metaByKey.get(it.key)!;
				const num = numberByKey.get(it.key) ?? 0;
				if (it.authorOnly) {
					return applyAffixes(formatInlineAuthors(meta, kind, isHtml), it.prefix, it.suffix, isHtml);
				}
				const loc = it.locator ? formatLocatorText(it.locator, it.label, kind) : "";
				const core = loc ? `${num}, ${isHtml ? escapeHtmlText(loc) : loc}` : String(num);
				return applyAffixes(core, it.prefix, it.suffix, isHtml);
			});
			const allAuthorOnly = cluster.every((it) => it.authorOnly);
			if (allAuthorOnly) return parts.join("; ");
			const joined = parts.join("; ");
			if (kind === "nature") return isHtml ? `<sup>${joined}</sup>` : joined;
			return kind === "ieee" ? `[${joined}]` : `(${joined})`;
		}

		// Author-date & MLA styles
		const allAuthorOnly = cluster.every((it) => it.authorOnly);
		const parts = cluster.map((it) => {
			const meta = metaByKey.get(it.key)!;
			const author = formatInlineAuthors(meta, kind, isHtml);
			const year = displayYearByKey.get(it.key) || "n.d.";
			const loc = it.locator ? formatLocatorText(it.locator, it.label, kind) : "";
			const locEsc = isHtml ? escapeHtmlText(loc) : loc;

			if (it.authorOnly) {
				return applyAffixes(author, it.prefix, it.suffix, isHtml);
			}

			let core = "";
			if (kind === "mla") {
				if (it.suppressAuthor) {
					core = locEsc || (isHtml ? escapeHtmlText(year) : year);
				} else if (locEsc) {
					const isPage = !it.label || it.label.toLowerCase() === "page";
					core = isPage ? `${author} ${locEsc}` : `${author}, ${locEsc}`;
				} else {
					core = author;
				}
			} else if (kind === "chicago") {
				if (it.suppressAuthor) {
					core = locEsc ? `${year}, ${locEsc}` : year;
				} else {
					core = locEsc ? `${author} ${year}, ${locEsc}` : `${author} ${year}`;
				}
			} else {
				// APA & Harvard
				if (it.suppressAuthor) {
					core = locEsc ? `${year}, ${locEsc}` : year;
				} else {
					core = locEsc ? `${author}, ${year}, ${locEsc}` : `${author}, ${year}`;
				}
			}

			return applyAffixes(core, it.prefix, it.suffix, isHtml);
		});

		if (allAuthorOnly) {
			return parts.join("; ");
		}
		return `(${parts.join("; ")})`;
	});

	// Format bibliography.
	let bibliography = "";
	if (wantBibliography && appearanceOrder.length > 0) {
		const bibOrder = isNumericStyleKind(kind) ? appearanceOrder : sortedAuthorKeys;
		const entries = bibOrder.map((key, idx) =>
			formatBibEntry(
				metaByKey.get(key)!,
				displayYearByKey.get(key) ?? "",
				idx + 1,
				kind,
				isHtml,
			),
		);
		if (isHtml) {
			bibliography = `<div class="csl-bib-body">${entries
				.map((e) => `<div class="csl-entry">${e}</div>`)
				.join("")}</div>`;
		} else {
			bibliography = entries.join("\n");
		}
	}

	return {
		citations,
		bibliography,
		style,
		engine: "zinc-local",
		citationCount: citations.length,
	};
}
