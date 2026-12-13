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
