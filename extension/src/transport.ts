// SPDX-License-Identifier: Apache-2.0

import {
	BUILTIN_CITE_STYLES,
	formatCitationDocumentLocal,
	formatCitationPreviewLocal,
	getPreviewSampleClusters,
	getPreviewSampleItems,
	normalizePreviewRefType,
	type LocalCiteItemRecord,
} from "./gdocs_cite_core.ts";
import { FramedPortClient, ProtocolError, decodeUtf8, encodeBase64 } from "./protocol.ts";
import {
	DEFAULT_NATIVE_HOST_NAME,
	DEFAULT_SETTINGS,
	normalizeNativeHostName,
	type CapturedPage,
	type CiteDocumentClusterInput,
	type CiteDocumentData,
	type CiteDocumentPayload,
	type CiteEngineChoice,
	type CitePreviewRefType,
	type CiteRpcResponse,
	type CiteSearchData,
	type CiteSearchItem,
	type CiteStyleSummary,
	type CiteStylesData,
	type CollectionSummary,
	type ConcreteCiteEngine,
	type DesktopUiThemeData,
	type ExistingItemMatch,
	type ExistingPdfAttachment,
	type ExtensionSettings,
	type GdocsCiteItem,
	type PortLike,
	type SaveResult,
	type TransportMode,
} from "./types.ts";

export const DEFAULT_DESKTOP_HEALTH_TIMEOUT_MS = 800;
export const DEFAULT_HELLO_TIMEOUT_MS = 3_000;
export const DEFAULT_PORT_REQUEST_TIMEOUT_MS = 30_000;

export interface TransportDeps {
	fetch?: typeof fetch;
	connectNative?: (hostName: string) => PortLike;
	connectBrowserDb?: () => PortLike;
	ensureBrowserDb?: () => Promise<void>;
	desktopHealthTimeoutMs?: number;
	helloTimeoutMs?: number;
	portRequestTimeoutMs?: number;
}

export interface ProbeResult {
	mode: TransportMode;
	desktopVersion?: string;
	error?: string;
}

export interface CollectionsResult {
	mode: TransportMode;
	desktopVersion?: string;
	collections: CollectionSummary[];
	error?: string;
}

export interface SaveOptions {
	collectionKey?: string;
	tags?: string[];
	includePdf?: boolean;
}

/** Query for {@link ZincTransport.lookupExistingItem}; any subset of identifiers may be given. */
export interface ExistingItemQuery {
	url?: string;
	canonicalUrl?: string;
	doi?: string;
	pmid?: string;
	arxiv?: string;
}

export type AttachPdfBytesResult =
	| { ok: true; attachmentKey: string; mode: TransportMode }
	| { ok: false; error: string; mode?: TransportMode };

export type OpenAttachmentResult =
	| { ok: true; openedInApp?: boolean; openUrl?: string; pdfBase64?: string }
	| { ok: false; error: string };

export type RevealItemResult =
	| { ok: true; openedInApp?: boolean; openLibrary?: boolean }
	| { ok: false; error: string };

interface HttpCallResult {
	status: number;
	data: unknown;
}

interface ActiveBackend {
	mode: Exclude<TransportMode, "offline">;
	desktopVersion?: string;
	callApi: (method: string, path: string, body?: unknown) => Promise<HttpCallResult>;
	callMethod?: (
		method: string,
		http: string,
		body?: unknown,
	) => Promise<HttpCallResult>;
	/** GET raw response bytes (the JSON-decoding `callApi` would corrupt a PDF). */
	callBinary: (path: string) => Promise<{ status: number; body: Uint8Array }>;
}

function normalizeTags(tags?: string[]): string[] {
	if (!Array.isArray(tags)) return [];
	const seen = new Set<string>();
	const out: string[] = [];
	for (const raw of tags) {
		const trimmed = String(raw ?? "").trim();
		if (trimmed && !seen.has(trimmed)) {
			seen.add(trimmed);
			out.push(trimmed);
		}
	}
	return out;
}

function normalizeCollections(raw: unknown): CollectionSummary[] {
	const list = Array.isArray(raw)
		? raw
		: raw && typeof raw === "object" && Array.isArray((raw as { collections?: unknown }).collections)
			? ((raw as { collections: unknown[] }).collections)
			: [];

	const out: CollectionSummary[] = [];
	for (const entry of list) {
		if (!entry || typeof entry !== "object") continue;
		const obj = entry as Record<string, unknown>;
		const key = typeof obj.key === "string" ? obj.key : "";
		const name = typeof obj.name === "string" ? obj.name : "";
		if (!key) continue;
		out.push({
			key,
			name: name || key,
			parentKey:
				typeof obj.parentKey === "string"
					? obj.parentKey
					: typeof obj.parent_key === "string"
						? obj.parent_key
						: null,
			itemCount:
				typeof obj.itemCount === "number"
					? obj.itemCount
					: typeof obj.item_count === "number"
						? obj.item_count
						: undefined,
			libraryId:
				typeof obj.libraryId === "number"
					? obj.libraryId
					: typeof obj.library_id === "number"
						? obj.library_id
						: undefined,
		});
	}
	return out;
}

function extractErrorMessage(data: unknown, fallback: string): string {
	if (data && typeof data === "object") {
		const obj = data as Record<string, unknown>;
		if (typeof obj.error === "string" && obj.error.trim()) return obj.error.trim();
		if (typeof obj.message === "string" && obj.message.trim()) return obj.message.trim();
	}
	if (typeof data === "string" && data.trim()) return data.trim();
	return fallback;
}

function extractItemFields(rawItem: unknown): {
	key?: string;
	title?: string;
	itemType?: string;
} {
	if (!rawItem || typeof rawItem !== "object") return {};
	const item = rawItem as Record<string, unknown>;
	const data =
		item.data && typeof item.data === "object"
			? (item.data as Record<string, unknown>)
			: undefined;

	const key =
		(typeof data?.key === "string" && data.key) ||
		(typeof item.key === "string" && item.key) ||
		undefined;
	const title =
		(typeof data?.title === "string" && data.title) ||
		(typeof item.title === "string" && item.title) ||
		undefined;
	const itemType =
		(typeof data?.itemType === "string" && data.itemType) ||
		(typeof item.itemType === "string" && item.itemType) ||
		undefined;
	return { key, title, itemType };
}

function parseAddUrlResponse(
	data: unknown,
	fallbackTitle: string,
	mode: TransportMode,
): SaveResult {
	if (!data || typeof data !== "object") {
		return { ok: false, error: "Unexpected response from Zinc", mode };
	}
	const obj = data as Record<string, unknown>;
	const fromItem = extractItemFields(obj.item);
	const key =
		fromItem.key ||
		(typeof obj.key === "string" && obj.key) ||
		(typeof obj.existingKey === "string" && obj.existingKey) ||
		"";
	const duplicate = Boolean(obj.duplicate || (!obj.item && obj.existingKey));
	const title =
		fromItem.title ||
		(typeof obj.title === "string" && obj.title) ||
		fallbackTitle;
	const itemType =
		fromItem.itemType ||
		(typeof obj.itemType === "string" && obj.itemType) ||
		undefined;
	const pdfUrl = typeof obj.pdfUrl === "string" ? obj.pdfUrl : undefined;
	const pdfAttachmentKey =
		typeof obj.pdfAttachmentKey === "string" && obj.pdfAttachmentKey
			? obj.pdfAttachmentKey
			: undefined;
	const pdfAttached = typeof obj.pdfAttached === "boolean" ? obj.pdfAttached : undefined;
	const pdfError =
		typeof obj.pdfError === "string" && obj.pdfError.trim() ? obj.pdfError.trim() : undefined;

	if (!key) {
		return {
			ok: false,
			error: extractErrorMessage(data, "Zinc did not return a saved item key"),
			mode,
		};
	}

	return {
		ok: true,
		key,
		title,
		...(itemType ? { itemType } : {}),
		duplicate: duplicate || undefined,
		mode,
		...(pdfUrl ? { pdfUrl } : {}),
		...(pdfAttachmentKey ? { pdfAttachmentKey } : {}),
		...(pdfAttached !== undefined ? { pdfAttached } : {}),
		...(pdfError ? { pdfError } : {}),
	};
}

function normalizePdfAttachment(raw: unknown): ExistingPdfAttachment | undefined {
	if (!raw || typeof raw !== "object") return undefined;
	const obj = raw as Record<string, unknown>;
	if (typeof obj.key !== "string" || !obj.key) return undefined;
	return {
		key: obj.key,
		title: typeof obj.title === "string" ? obj.title : "",
		contentType: typeof obj.contentType === "string" ? obj.contentType : "application/pdf",
		hasFile: obj.hasFile === true,
	};
}

/** Accepts a bare match or one wrapped as `{ item }` / `{ match }` / `{ existingItem }`. */
function normalizeExistingItem(raw: unknown): ExistingItemMatch | null {
	if (!raw || typeof raw !== "object") return null;
	const wrapper = raw as Record<string, unknown>;
	const inner = wrapper.item ?? wrapper.match ?? wrapper.existingItem ?? raw;
	if (!inner || typeof inner !== "object") return null;
	const obj = inner as Record<string, unknown>;
	if (typeof obj.key !== "string" || !obj.key) return null;
	const pdfAttachment = normalizePdfAttachment(obj.pdfAttachment);
	return {
		key: obj.key,
		title: typeof obj.title === "string" ? obj.title : "",
		itemType: typeof obj.itemType === "string" ? obj.itemType : "",
		collections: Array.isArray(obj.collections)
			? obj.collections.filter((c): c is string => typeof c === "string")
			: [],
		...(pdfAttachment ? { pdfAttachment } : {}),
	};
}

function extractCreatedKey(data: unknown): string | undefined {
	if (!data || typeof data !== "object") return undefined;
	const obj = data as Record<string, unknown>;
	for (const candidate of [obj.attachment, obj.item, obj]) {
		const fields = extractItemFields(candidate);
		if (fields.key) return fields.key;
	}
	return typeof obj.attachmentKey === "string" && obj.attachmentKey ? obj.attachmentKey : undefined;
}

const PDF_NOT_REPORTED_ERROR =
	"This Zinc backend did not download the PDF. Update Zinc Desktop to attach PDFs.";

/**
 * Make the PDF attachment outcome explicit. A save that asked for a PDF is only reported as
 * attached when the backend said so: backends that predate PDF attachment (or run offline) saved
 * metadata only, and the caller must not show that as a clean success.
 */
function withPdfOutcome(result: SaveResult, pdfRequested: boolean, fallbackError: string): SaveResult {
	if (!result.ok || result.duplicate) return result;
	if (result.pdfAttached === true) {
		const { pdfError: _ignored, ...rest } = result;
		return rest;
	}
	if (!pdfRequested && result.pdfError === undefined) return result;
	return { ...result, pdfAttached: false, pdfError: result.pdfError ?? fallbackError };
}

function parseAddIdentifierResponse(
	data: unknown,
	identifier: string,
	mode: TransportMode,
): SaveResult {
	if (!data || typeof data !== "object") {
		return { ok: false, error: "Unexpected response from Zinc", mode };
	}
	const obj = data as Record<string, unknown>;

	if (Array.isArray(obj.added) && obj.added.length > 0) {
		const first = extractItemFields(obj.added[0]);
		if (first.key) {
			return {
				ok: true,
				key: first.key,
				title: first.title || identifier,
				...(first.itemType ? { itemType: first.itemType } : {}),
				mode,
			};
		}
	}

	if (Array.isArray(obj.existing) && obj.existing.length > 0) {
		const first = obj.existing[0] as Record<string, unknown>;
		const key = typeof first?.key === "string" ? first.key : "";
		if (key) {
			return {
				ok: true,
				key,
				title: typeof first.title === "string" && first.title ? first.title : identifier,
				...(typeof first.itemType === "string" && first.itemType
					? { itemType: first.itemType }
					: {}),
				duplicate: true,
				mode,
			};
		}
	}

	const fromItem = extractItemFields(obj.item);
	const directKey =
		fromItem.key ||
		(typeof obj.key === "string" && obj.key) ||
		(typeof obj.existingKey === "string" && obj.existingKey) ||
		"";
	if (directKey) {
		return {
			ok: true,
			key: directKey,
			title:
				fromItem.title ||
				(typeof obj.title === "string" && obj.title) ||
				identifier,
			...(fromItem.itemType ? { itemType: fromItem.itemType } : {}),
			duplicate: Boolean(obj.duplicate || (!obj.item && obj.existingKey)) || undefined,
			mode,
		};
	}

	if (Array.isArray(obj.failed) && obj.failed.length > 0) {
		const errors = obj.failed
			.map((f) =>
				f && typeof f === "object" && typeof (f as { error?: unknown }).error === "string"
					? (f as { error: string }).error
					: "",
			)
			.filter(Boolean);
		if (errors.length > 0) {
			return { ok: false, error: errors.join("; "), mode };
		}
	}

	return {
		ok: false,
		error: extractErrorMessage(data, `Could not resolve identifier "${identifier}"`),
		mode,
	};
}

function decodeHtmlEntities(input: string): string {
	return input
		.replace(/&amp;/gi, "&")
		.replace(/&lt;/gi, "<")
		.replace(/&gt;/gi, ">")
		.replace(/&quot;/gi, '"')
		.replace(/&#39;|&apos;/gi, "'")
		.replace(/&#(\d+);/g, (_, d) => String.fromCodePoint(Number(d)))
		.replace(/&#x([0-9a-f]+);/gi, (_, h) => String.fromCodePoint(parseInt(h, 16)));
}

function parseMetaTags(html: string): Map<string, string[]> {
	const map = new Map<string, string[]>();
	const tagRe = /<meta\b[^>]*>/gi;
	const attrRe = /([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))/g;
	for (const match of html.matchAll(tagRe)) {
		const tag = match[0];
		let key = "";
		let content = "";
		for (const attr of tag.matchAll(attrRe)) {
			const name = attr[1]!.toLowerCase();
			const val = decodeHtmlEntities((attr[2] ?? attr[3] ?? attr[4] ?? "").trim());
			if ((name === "name" || name === "property") && !key) {
				key = val.toLowerCase();
			} else if (name === "content") {
				content = val;
			}
		}
		if (key && content) {
			const list = map.get(key) ?? [];
			list.push(content);
			map.set(key, list);
		}
	}
	return map;
}

function splitAuthorName(raw: string): { creatorType: string; firstName?: string; lastName?: string; name?: string } {
	const trimmed = raw.trim();
	if (trimmed.includes(",")) {
		const [last, ...rest] = trimmed.split(",");
		const first = rest.join(",").trim();
		if (last?.trim() && first) {
			return { creatorType: "author", firstName: first, lastName: last.trim() };
		}
	}
	const parts = trimmed.split(/\s+/).filter(Boolean);
	if (parts.length >= 2) {
		const lastName = parts.pop()!;
		return { creatorType: "author", firstName: parts.join(" "), lastName };
	}
	return { creatorType: "author", name: trimmed };
}

function flattenJsonLdObjects(node: unknown, out: Array<Record<string, unknown>>): void {
	if (!node || typeof node !== "object") return;
	if (Array.isArray(node)) {
		for (const entry of node) flattenJsonLdObjects(entry, out);
		return;
	}
	const obj = node as Record<string, unknown>;
	if (Array.isArray(obj["@graph"])) {
		flattenJsonLdObjects(obj["@graph"], out);
	}
	if (obj["@type"]) out.push(obj);
}

function extractJsonLdBlocks(html: string): Array<Record<string, unknown>> {
	const out: Array<Record<string, unknown>> = [];
	const re = /<script\b[^>]*type\s*=\s*["']application\/ld\+json["'][^>]*>([\s\S]*?)<\/script>/gi;
	for (const m of html.matchAll(re)) {
		const raw = (m[1] ?? "").trim();
		if (!raw) continue;
		try {
			flattenJsonLdObjects(JSON.parse(raw), out);
		} catch {
			// ignore malformed JSON-LD blocks
		}
	}
	return out;
}

function jsonLdTypes(obj: Record<string, unknown>): string[] {
	const raw = obj["@type"];
	if (typeof raw === "string") return [raw.toLowerCase()];
	if (Array.isArray(raw)) return raw.filter((t): t is string => typeof t === "string").map((t) => t.toLowerCase());
	return [];
}

function jsonLdAuthorNames(raw: unknown): string[] {
	if (!raw) return [];
	if (typeof raw === "string") return raw.trim() ? [raw.trim()] : [];
	if (Array.isArray(raw)) return raw.flatMap((entry) => jsonLdAuthorNames(entry));
	if (typeof raw === "object") {
		const obj = raw as Record<string, unknown>;
		if (typeof obj.name === "string" && obj.name.trim()) return [obj.name.trim()];
	}
	return [];
}

/**
 * Lightweight client-side HTML metadata fallback used only when a legacy backend
 * returns 404 on `/api/add/url`. Preserves scholarly (`citation_*`), news/article
 * JSON-LD, OpenGraph, and Wikipedia metadata instead of discarding `page.html`.
 */
export function extractFallbackItemFromHtml(
	page: CapturedPage,
	tags: string[],
): Record<string, unknown> {
	const url = page.canonicalUrl || page.url;
	const item: Record<string, unknown> = {
		itemType: "webpage",
		title: page.title || url,
		url,
		tags: tags.map((tag) => ({ tag })),
	};
	const html = page.html;
	if (!html) return item;

	const meta = parseMetaTags(html);
	const first = (...keys: string[]): string | undefined => {
		for (const k of keys) {
			const v = meta.get(k)?.[0];
			if (v) return v;
		}
		return undefined;
	};

	const citationTitle = first("citation_title", "dc.title");
	const citationJournal = first("citation_journal_title", "citation_conference_title");
	const citationAuthors = meta.get("citation_author") ?? meta.get("dc.creator") ?? [];
	const citationDate = first("citation_publication_date", "citation_date", "dc.date");
	const citationDoi = first("citation_doi");
	const citationVolume = first("citation_volume");
	const citationIssue = first("citation_issue");
	const firstPage = first("citation_firstpage");
	const lastPage = first("citation_lastpage");
	const citationIssn = first("citation_issn");
	const description = first("citation_abstract", "og:description", "description");

	if (citationTitle || citationJournal || citationDoi) {
		item.itemType = "journalArticle";
		if (citationTitle) item.title = citationTitle;
		if (citationJournal) item.publicationTitle = citationJournal;
		if (citationDate) item.date = citationDate;
		if (citationDoi) item.DOI = citationDoi.replace(/^https?:\/\/(?:dx\.)?doi\.org\//i, "");
		if (citationVolume) item.volume = citationVolume;
		if (citationIssue) item.issue = citationIssue;
		if (firstPage) item.pages = lastPage ? `${firstPage}-${lastPage}` : firstPage;
		if (citationIssn) item.ISSN = citationIssn;
		if (citationAuthors.length > 0) {
			item.creators = citationAuthors.map(splitAuthorName);
		}
		if (description) item.abstractNote = description;
		return item;
	}

	const jsonLd = extractJsonLdBlocks(html);
	for (const block of jsonLd) {
		const types = jsonLdTypes(block);
		const isScholarly = types.some((t) => t.includes("scholarlyarticle"));
		const isNews = types.some((t) => t.includes("newsarticle"));
		const isBlog = types.some((t) => t.includes("blogposting"));
		const isBook = types.some((t) => t === "book");
		if (!isScholarly && !isNews && !isBlog && !isBook) continue;

		item.itemType = isScholarly
			? "journalArticle"
			: isNews
				? "newspaperArticle"
				: isBlog
					? "blogPost"
					: "book";
		if (typeof block.headline === "string" && block.headline.trim()) {
			item.title = decodeHtmlEntities(block.headline.trim());
		} else if (typeof block.name === "string" && block.name.trim()) {
			item.title = decodeHtmlEntities(block.name.trim());
		}
		const authors = jsonLdAuthorNames(block.author);
		if (authors.length > 0) item.creators = authors.map(splitAuthorName);
		if (typeof block.datePublished === "string" && block.datePublished.trim()) {
			item.date = block.datePublished.trim();
		}
		const pub = block.publisher;
		if (pub && typeof pub === "object" && typeof (pub as { name?: unknown }).name === "string") {
			const pubName = ((pub as { name: string }).name).trim();
			if (pubName) item.publicationTitle = pubName;
		}
		if (typeof block.description === "string" && block.description.trim()) {
			item.abstractNote = decodeHtmlEntities(block.description.trim());
		}
		return item;
	}

	try {
		const host = new URL(url).hostname.toLowerCase();
		if (host.endsWith(".wikipedia.org") || host === "wikipedia.org") {
			item.itemType = "encyclopediaArticle";
			item.encyclopediaTitle = "Wikipedia";
			const ogTitle = first("og:title");
			const baseTitle = ogTitle || page.title || url;
			item.title = baseTitle.replace(/\s*[-–—]\s*Wikipedia\s*$/i, "").trim() || baseTitle;
			if (description) item.abstractNote = description;
			return item;
		}
	} catch {
		// ignore malformed URL
	}

	const ogTitle = first("og:title");
	const siteName = first("og:site_name");
	const pubTime = first("article:published_time");
	if (ogTitle) item.title = ogTitle;
	if (siteName) item.websiteTitle = siteName;
	if (pubTime) item.date = pubTime;
	if (description) item.abstractNote = description;
	return item;
}

function summarizeLibraryCreators(raw: unknown): string | undefined {
	if (typeof raw === "string" && raw.trim()) return raw.trim();
	if (!Array.isArray(raw) || raw.length === 0) return undefined;
	const names: string[] = [];
	for (const entry of raw) {
		if (typeof entry === "string" && entry.trim()) {
			names.push(entry.trim());
		} else if (entry && typeof entry === "object") {
			const c = entry as Record<string, unknown>;
			if (typeof c.lastName === "string" && c.lastName.trim()) {
				const first = typeof c.firstName === "string" ? c.firstName.trim() : "";
				names.push(first ? `${c.lastName.trim()}, ${first[0]}.` : c.lastName.trim());
			} else if (typeof c.name === "string" && c.name.trim()) {
				names.push(c.name.trim());
			}
		}
	}
	return names.length > 0 ? names.join("; ") : undefined;
}

function extractLibraryYear(obj: Record<string, unknown>): string | undefined {
	if (typeof obj.year === "number" && Number.isFinite(obj.year) && obj.year > 0) {
		return String(Math.trunc(obj.year));
	}
	if (typeof obj.year === "string" && obj.year.trim()) {
		return obj.year.trim();
	}
	if (typeof obj.date === "string") {
		const m = /\b(\d{4})\b/.exec(obj.date);
		if (m) return m[1];
	}
	return undefined;
}

function normalizeLibraryItemsToCiteSearchData(
	raw: unknown,
	fallbackQuery: string,
): CiteSearchData {
	const list = Array.isArray(raw)
		? raw
		: raw && typeof raw === "object" && Array.isArray((raw as { items?: unknown }).items)
			? ((raw as { items: unknown[] }).items)
			: [];
	const items: CiteSearchItem[] = [];
	for (const entry of list) {
		if (!entry || typeof entry !== "object") continue;
		const outer = entry as Record<string, unknown>;
		const inner =
			outer.data && typeof outer.data === "object"
				? { ...outer, ...(outer.data as Record<string, unknown>) }
				: outer;
		const key = typeof inner.key === "string" ? inner.key.trim() : "";
		if (!key) continue;
		const itemType = typeof inner.itemType === "string" ? inner.itemType.trim() : undefined;
		if (itemType === "attachment" || itemType === "note" || itemType === "annotation") continue;
		const title =
			typeof inner.title === "string" && inner.title.trim() ? inner.title.trim() : key;
		const creators =
			(typeof inner.creatorsSummary === "string" && inner.creatorsSummary.trim()
				? inner.creatorsSummary.trim()
				: undefined) ?? summarizeLibraryCreators(inner.creators);
		const year = extractLibraryYear(inner);
		const publication =
			(typeof inner.publication === "string" && inner.publication.trim()) ||
			(typeof inner.publicationTitle === "string" && inner.publicationTitle.trim()) ||
			(typeof inner.bookTitle === "string" && inner.bookTitle.trim()) ||
			(typeof inner.websiteTitle === "string" && inner.websiteTitle.trim()) ||
			undefined;
		const fieldsObj =
			inner.fields && typeof inner.fields === "object"
				? (inner.fields as Record<string, unknown>)
				: undefined;
		const citekey =
			(typeof inner.citekey === "string" && inner.citekey.trim()) ||
			(typeof inner.citationKey === "string" && inner.citationKey.trim()) ||
			(typeof fieldsObj?.citationKey === "string" && fieldsObj.citationKey.trim()) ||
			undefined;

		items.push({
			key,
			title,
			...(itemType ? { itemType } : {}),
			...(creators ? { creators } : {}),
			...(year ? { year } : {}),
			...(publication ? { publication } : {}),
			...(citekey ? { citekey } : {}),
		});
	}
	const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
	const total =
		typeof obj.total === "number" && Number.isFinite(obj.total) ? obj.total : items.length;
	return { query: fallbackQuery, total, items };
}

function normalizeDesktopUiThemeData(raw: unknown): DesktopUiThemeData | null {
	if (!raw || typeof raw !== "object") return null;
	const obj = raw as Record<string, unknown>;
	const pickStr = (...keys: string[]): string | undefined => {
		for (const k of keys) {
			const v = obj[k];
			if (typeof v === "string" && v.trim().length > 0) return v.trim();
		}
		return undefined;
	};
	const out: DesktopUiThemeData = {
		available: obj.available !== false,
		dark: obj.dark === true,
	};
	const tokenPairs: ReadonlyArray<readonly [keyof DesktopUiThemeData, string[]]> = [
		["name", ["name"]],
		["canvas", ["canvas"]],
		["topbar", ["topbar"]],
		["card", ["card"]],
		["page", ["page"]],
		["muted", ["muted"]],
		["ink", ["ink"]],
		["ink2", ["ink2", "ink_2", "ink-2"]],
		["ink3", ["ink3", "ink_3", "ink-3"]],
		["border", ["border"]],
		["borderSoft", ["borderSoft", "border_soft", "border-soft"]],
		["input", ["input"]],
		["secondary", ["secondary"]],
		["secondaryHover", ["secondaryHover", "secondary_hover", "secondary-hover"]],
		["secondaryInk", ["secondaryInk", "secondary_ink", "secondary-ink"]],
		["primary", ["primary"]],
		["primaryDeep", ["primaryDeep", "primary_deep", "primary-deep"]],
		["onPrimary", ["onPrimary", "on_primary", "on-primary"]],
		["primarySoft", ["primarySoft", "primary_soft", "primary-soft"]],
		["primaryTint", ["primaryTint", "primary_tint", "primary-tint"]],
		["primaryLine", ["primaryLine", "primary_line", "primary-line"]],
		["journal", ["journal"]],
		["ruleTop", ["ruleTop", "rule_top", "rule-top"]],
		["errorSoft", ["errorSoft", "error_soft", "error-soft"]],
		["errorInk", ["errorInk", "error_ink", "error-ink"]],
		["fontSans", ["fontSans", "font_sans", "font-sans"]],
		["fontTitle", ["fontTitle", "font_title", "font-title", "fontDisplay", "font_display"]],
		["fontMono", ["fontMono", "font_mono", "font-mono"]],
	];
	for (const [targetKey, sourceKeys] of tokenPairs) {
		const val = pickStr(...sourceKeys);
		if (val !== undefined) {
			out[targetKey] = val;
		}
	}
	return out;
}

function normalizeCiteSearchData(raw: unknown, fallbackQuery: string): CiteSearchData {
	const list = Array.isArray(raw)
		? raw
		: raw && typeof raw === "object" && Array.isArray((raw as { items?: unknown }).items)
			? ((raw as { items: unknown[] }).items)
			: [];
	const items: CiteSearchItem[] = [];
	for (const entry of list) {
		if (!entry || typeof entry !== "object") continue;
		const obj = entry as Record<string, unknown>;
		const key = typeof obj.key === "string" ? obj.key.trim() : "";
		if (!key) continue;
		items.push({
			key,
			title: typeof obj.title === "string" && obj.title.trim() ? obj.title : key,
			...(typeof obj.itemType === "string" && obj.itemType ? { itemType: obj.itemType } : {}),
			...(typeof obj.creators === "string" && obj.creators ? { creators: obj.creators } : {}),
			...(typeof obj.year === "string" && obj.year ? { year: obj.year } : {}),
			...(typeof obj.publication === "string" && obj.publication
				? { publication: obj.publication }
				: {}),
			...(typeof obj.citekey === "string" && obj.citekey ? { citekey: obj.citekey } : {}),
		});
	}
	const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
	const query = typeof obj.query === "string" ? obj.query : fallbackQuery;
	const total = typeof obj.total === "number" && Number.isFinite(obj.total) ? obj.total : items.length;
	return { query, total, items };
}

function normalizeCiteStylesData(raw: unknown): CiteStylesData {
	const list = Array.isArray(raw)
		? raw
		: raw && typeof raw === "object" && Array.isArray((raw as { styles?: unknown }).styles)
			? ((raw as { styles: unknown[] }).styles)
			: [];
	const styles: CiteStyleSummary[] = [];
	for (const entry of list) {
		if (!entry || typeof entry !== "object") continue;
		const obj = entry as Record<string, unknown>;
		const id = typeof obj.id === "string" ? obj.id.trim() : "";
		if (!id) continue;
		const title =
			typeof obj.title === "string" && obj.title.trim() ? obj.title.trim() : id;
		styles.push({
			id,
			title,
			...(typeof obj.category === "string" && obj.category ? { category: obj.category } : {}),
			...(typeof obj.format === "string" && obj.format ? { format: obj.format } : {}),
			...(typeof obj.defaultLocale === "string" && obj.defaultLocale
				? { defaultLocale: obj.defaultLocale }
				: {}),
			...(typeof obj.isCustom === "boolean" ? { isCustom: obj.isCustom } : {}),
		});
	}
	return { styles };
}

function normalizeConcreteCiteEngine(raw: unknown): ConcreteCiteEngine | undefined {
	if (raw === "citeproc-rs" || raw === "citeproc-js" || raw === "hayagriva") {
		return raw;
	}
	return undefined;
}

function normalizeCiteDocumentRequest(
	payload: CiteDocumentPayload,
	defaultEngine?: CiteEngineChoice,
): {
	style: string;
	locale?: string;
	engine?: ConcreteCiteEngine;
	format: "html" | "text";
	wantBibliography: boolean;
	docId?: string;
	itemKeys: string[];
	items?: Array<Record<string, unknown>>;
	clusters: Array<{
		id: string;
		items: Array<Record<string, unknown>>;
		noteIndex?: number;
		unsorted?: boolean;
	}>;
} {
	const style =
		typeof payload.style === "string" && payload.style.trim() ? payload.style.trim() : "apa";
	const engine =
		normalizeConcreteCiteEngine(payload.engine) ?? normalizeConcreteCiteEngine(defaultEngine);
	const format: "html" | "text" = payload.format === "text" ? "text" : "html";
	const wantBibliography = payload.wantBibliography !== false;
	const rawClusters = payload.clusters ?? payload.citations ?? [];

	const inlineItems =
		Array.isArray(payload.items) && payload.items.length > 0 ? payload.items : undefined;
	const inlineKeySet = new Set<string>();
	if (inlineItems) {
		for (const item of inlineItems) {
			if (!item || typeof item !== "object") continue;
			const k = String(item.key ?? item.id ?? "").trim();
			if (k) inlineKeySet.add(k);
		}
	}

	const keySet = new Set<string>();
	if (Array.isArray(payload.itemKeys)) {
		for (const k of payload.itemKeys) {
			const trimmed = String(k ?? "").trim();
			if (trimmed && !inlineKeySet.has(trimmed)) keySet.add(trimmed);
		}
	}

	const clusters: Array<{
		id: string;
		items: Array<Record<string, unknown>>;
		noteIndex?: number;
		unsorted?: boolean;
	}> = [];

	for (let i = 0; i < rawClusters.length; i++) {
		const raw = rawClusters[i];
		const clusterObj: CiteDocumentClusterInput = Array.isArray(raw)
			? { id: `c${i}`, items: raw }
			: (raw as CiteDocumentClusterInput);
		const rawItems: GdocsCiteItem[] = Array.isArray(clusterObj?.items) ? clusterObj.items : [];
		const items: Array<Record<string, unknown>> = [];

		for (const item of rawItems) {
			const id = String(item?.key ?? item?.id ?? "").trim();
			if (!id) continue;
			if (!inlineKeySet.has(id)) {
				keySet.add(id);
			}
			const entry: Record<string, unknown> = { id };
			if (typeof item.locator === "string" && item.locator.length > 0) {
				entry.locator = item.locator;
			}
			if (typeof item.label === "string" && item.label.trim().length > 0) {
				entry.label = item.label.trim();
			}
			if (typeof item.prefix === "string" && item.prefix.length > 0) {
				entry.prefix = item.prefix;
			}
			if (typeof item.suffix === "string" && item.suffix.length > 0) {
				entry.suffix = item.suffix;
			}
			if (item.suppressAuthor === true) {
				entry["suppress-author"] = true;
			}
			if (item.authorOnly === true) {
				entry["author-only"] = true;
			}
			items.push(entry);
		}

		clusters.push({
			id:
				typeof clusterObj?.id === "string" && clusterObj.id.trim().length > 0
					? clusterObj.id.trim()
					: `c${i}`,
			items,
			...(typeof clusterObj?.noteIndex === "number" ? { noteIndex: clusterObj.noteIndex } : {}),
			...(clusterObj?.unsorted === true ? { unsorted: true } : {}),
		});
	}

	return {
		style,
		...(typeof payload.locale === "string" && payload.locale.trim()
			? { locale: payload.locale.trim() }
			: {}),
		...(engine ? { engine } : {}),
		format,
		wantBibliography,
		...(typeof payload.docId === "string" && payload.docId.trim()
			? { docId: payload.docId.trim() }
			: {}),
		itemKeys: Array.from(keySet),
		...(inlineItems ? { items: inlineItems } : {}),
		clusters,
	};
}

function normalizeCiteDocumentData(raw: unknown, style: string): CiteDocumentData {
	const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
	let citations: string[] = [];

	if (Array.isArray(obj.citations)) {
		citations = obj.citations.map((c) => (typeof c === "string" ? c : String(c ?? "")));
	} else if (Array.isArray(obj.changes)) {
		const changes = obj.changes
			.filter(
				(c): c is { index?: unknown; text?: unknown } =>
					Boolean(c) && typeof c === "object",
			)
			.sort((a, b) => Number(a.index ?? 0) - Number(b.index ?? 0));
		citations = changes.map((c) => (typeof c.text === "string" ? c.text : ""));
	}

	const bibliography = typeof obj.bibliography === "string" ? obj.bibliography : "";
	const engine = typeof obj.engine === "string" ? obj.engine : undefined;
	const citationCount =
		typeof obj.citationCount === "number" && Number.isFinite(obj.citationCount)
			? obj.citationCount
			: citations.length;

	return {
		citations,
		bibliography,
		style,
		...(engine ? { engine } : {}),
		citationCount,
	};
}

export const FALLBACK_CONNECTOR_PORT = 23119;

async function parseFetchBody(res: Response): Promise<unknown> {
	const text = await res.text();
	if (!text) return null;
	try {
		return JSON.parse(text);
	} catch {
		return text;
	}
}

/**
 * 3-tier Zinc transport waterfall:
 *   1. Desktop HTTP (`http://127.0.0.1:${desktopPort}`)
 *   2. Native Messaging Host (`chrome.runtime.connectNative(nativeHostName)`)
 *   3. Browser WASM Library (`chrome.runtime.connect({ name: "zinc-db" })`)
 */
export class ZincTransport {
	private readonly fetchFn: typeof fetch;
	private readonly connectNativeFn: (hostName: string) => PortLike;
	private readonly connectBrowserDbFn: () => PortLike;
	private readonly ensureBrowserDbFn: () => Promise<void>;
	private readonly desktopHealthTimeoutMs: number;
	private readonly helloTimeoutMs: number;
	private readonly portRequestTimeoutMs: number;

	private nativeClient: { hostName: string; client: FramedPortClient; version?: string } | null =
		null;
	private browserClient: { client: FramedPortClient; version?: string } | null = null;
	private desktopProbeCache: {
		port: number;
		ok: boolean;
		version?: string;
		healthPath?: "/api/health" | "/connector/ping";
		error?: string;
		checkedAt: number;
	} | null = null;
	private readonly desktopProbeCacheTtlMs: number;

	constructor(deps: TransportDeps = {}) {
		this.fetchFn = deps.fetch ?? ((...args) => globalThis.fetch(...args));
		this.connectNativeFn =
			deps.connectNative ??
			((hostName: string) => {
				if (!globalThis.chrome?.runtime?.connectNative) {
					throw new Error("Native messaging is not available in this browser");
				}
				return globalThis.chrome.runtime.connectNative(hostName);
			});
		this.connectBrowserDbFn =
			deps.connectBrowserDb ??
			(() => {
				if (!globalThis.chrome?.runtime?.connect) {
					throw new Error("Extension runtime port API is unavailable");
				}
				return globalThis.chrome.runtime.connect({ name: "zinc-db" });
			});
		this.ensureBrowserDbFn =
			deps.ensureBrowserDb ??
			(async () => {
				if (!globalThis.chrome?.runtime?.sendMessage) {
					throw new Error("Extension runtime messaging is unavailable");
				}
				const reply = (await globalThis.chrome.runtime.sendMessage({
					zincEnsureDb: true,
				})) as { ok?: boolean; error?: string } | undefined;
				if (reply && reply.ok === false) {
					throw new Error(reply.error || "Failed to initialize browser library");
				}
			});
		this.desktopHealthTimeoutMs =
			deps.desktopHealthTimeoutMs ?? DEFAULT_DESKTOP_HEALTH_TIMEOUT_MS;
		this.helloTimeoutMs = deps.helloTimeoutMs ?? DEFAULT_HELLO_TIMEOUT_MS;
		this.portRequestTimeoutMs =
			deps.portRequestTimeoutMs ?? DEFAULT_PORT_REQUEST_TIMEOUT_MS;
		// Cache Desktop reachability briefly in production; custom mocked fetch in unit tests stays uncached unless opted in.
		this.desktopProbeCacheTtlMs = deps.fetch ? 0 : 4_000;
	}

	dispose(): void {
		this.desktopProbeCache = null;
		if (this.nativeClient) {
			this.nativeClient.client.close();
			this.nativeClient = null;
		}
		if (this.browserClient) {
			this.browserClient.client.close();
			this.browserClient = null;
		}
	}

	async probe(settings: ExtensionSettings): Promise<ProbeResult> {
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return { mode: "offline", error: resolved.error };
		}
		return {
			mode: resolved.backend.mode,
			desktopVersion: resolved.backend.desktopVersion,
		};
	}

	async listCollections(settings: ExtensionSettings, _retried = false): Promise<CollectionsResult> {
		const hadDesktopCache = Boolean(this.desktopProbeCache?.ok);
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return {
				mode: "offline",
				collections: [],
				error: resolved.error,
			};
		}

		const backend = resolved.backend;
		try {
			const res = await backend.callApi("GET", "/api/collections");
			if (res.status < 200 || res.status >= 300) {
				return {
					mode: backend.mode,
					desktopVersion: backend.desktopVersion,
					collections: [],
					error: extractErrorMessage(res.data, `HTTP ${res.status}`),
				};
			}
			return {
				mode: backend.mode,
				desktopVersion: backend.desktopVersion,
				collections: normalizeCollections(res.data),
			};
		} catch (err) {
			if (
				!_retried &&
				hadDesktopCache &&
				backend.mode === "desktop" &&
				settings.mode === "auto"
			) {
				this.desktopProbeCache = null;
				return this.listCollections(settings, true);
			}
			return {
				mode: backend.mode,
				desktopVersion: backend.desktopVersion,
				collections: [],
				error: err instanceof Error ? err.message : String(err),
			};
		}
	}

	async savePage(
		settings: ExtensionSettings,
		page: CapturedPage,
		options: SaveOptions = {},
		_retried = false,
	): Promise<SaveResult> {
		const hadDesktopCache = Boolean(this.desktopProbeCache?.ok);
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return {
				ok: false,
				mode: "offline",
				error: resolved.error || "Zinc is unavailable. Open Zinc Desktop or enable the browser library.",
			};
		}

		const backend = resolved.backend;
		// `""` is an explicit "My Library"; only an omitted key inherits the configured default.
		const collectionKey = (
			options.collectionKey !== undefined
				? options.collectionKey
				: (settings.defaultCollectionKey ?? "")
		).trim();
		const tags = normalizeTags(options.tags);
		const includePdf = options.includePdf ?? settings.autoAttachPdf;
		const pdfUrl = includePdf ? page.pdfUrl || (page.isPdf ? page.url : undefined) : undefined;

		const payload: Record<string, unknown> = {
			url: page.canonicalUrl || page.url,
			title: page.title || undefined,
			html: page.html,
			collectionKey: collectionKey || undefined,
			tags: tags.length > 0 ? tags : undefined,
			enrich: true,
		};
		const favIconUrl = page.favIconUrl?.trim();
		if (favIconUrl) {
			payload.favIconUrl = favIconUrl;
		}
		if (includePdf) {
			// Always request an attachment: with no page-advertised URL, Desktop resolves an
			// open-access PDF itself from the saved item's identifiers.
			payload.attachPdf = true;
			if (pdfUrl) payload.pdfUrl = pdfUrl;
		}

		try {
			const res = await backend.callApi("POST", "/api/add/url", payload);

			// Legacy / older Desktop fallback if `/api/add/url` is not mounted (404) or
			// rejected extension origins before the `zn-base` Origin fix (403 forbidden origin).
			if ((res.status === 404 || res.status === 403) && backend.callMethod) {
				return withPdfOutcome(
					await this.savePageViaConnectorSaveItems(backend, page, collectionKey, tags),
					Boolean(pdfUrl),
					"This Zinc version cannot attach PDFs from the extension. Update Zinc Desktop.",
				);
			}

			if (res.status < 200 || res.status >= 300) {
				return {
					ok: false,
					mode: backend.mode,
					error: extractErrorMessage(res.data, `Save failed (HTTP ${res.status})`),
				};
			}

			const parsed = parseAddUrlResponse(
				res.data,
				page.title || page.url,
				backend.mode,
			);

			if (parsed.ok && tags.length > 0 && !parsed.duplicate) {
				const alreadyApplied =
					res.data &&
					typeof res.data === "object" &&
					(res.data as { tagsApplied?: unknown }).tagsApplied === true;
				if (!alreadyApplied) {
					await this.applyTagsBestEffort(backend, parsed.key, tags);
				}
			}

			return withPdfOutcome(parsed, Boolean(pdfUrl), PDF_NOT_REPORTED_ERROR);
		} catch (err) {
			if (
				!_retried &&
				hadDesktopCache &&
				backend.mode === "desktop" &&
				settings.mode === "auto"
			) {
				this.desktopProbeCache = null;
				return this.savePage(settings, page, options, true);
			}
			return {
				ok: false,
				mode: backend.mode,
				error: err instanceof Error ? err.message : String(err),
			};
		}
	}

	async saveIdentifier(
		settings: ExtensionSettings,
		identifier: string,
		options: SaveOptions = {},
		_retried = false,
	): Promise<SaveResult> {
		const trimmed = identifier.trim();
		if (!trimmed) {
			return { ok: false, error: "Enter a DOI, PMID, arXiv ID, or ISBN." };
		}

		const hadDesktopCache = Boolean(this.desktopProbeCache?.ok);
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return {
				ok: false,
				mode: "offline",
				error: resolved.error || "Zinc is unavailable. Open Zinc Desktop or enable the browser library.",
			};
		}

		const backend = resolved.backend;
		// `""` is an explicit "My Library"; only an omitted key inherits the configured default.
		const collectionKey = (
			options.collectionKey !== undefined
				? options.collectionKey
				: (settings.defaultCollectionKey ?? "")
		).trim();
		const tags = normalizeTags(options.tags);

		const payload: Record<string, unknown> = {
			text: trimmed,
			identifier: trimmed,
			collectionKey: collectionKey || undefined,
			tags: tags.length > 0 ? tags : undefined,
		};

		try {
			// Primary Rust core route is `/api/add/identifier`; fall back to `/api/add/identifiers` and `/api/add` on 404.
			let activeBackend = backend;
			let res = await activeBackend.callApi("POST", "/api/add/identifier", payload);
			// Older Desktop daemons before the `zn-base` Origin fix reject extension origins with 403.
			// In auto mode, fall back cleanly to the Native Messaging Host so identifier saves still work.
			if (
				res.status === 403 &&
				activeBackend.mode === "desktop" &&
				settings.mode === "auto"
			) {
				const nativeAttempt = await this.tryNative(settings.nativeHostName);
				if (nativeAttempt.backend) {
					activeBackend = nativeAttempt.backend;
					res = await activeBackend.callApi("POST", "/api/add/identifier", payload);
				}
			}
			if (res.status === 404) {
				res = await activeBackend.callApi("POST", "/api/add/identifiers", payload);
			}
			if (res.status === 404) {
				res = await activeBackend.callApi("POST", "/api/add", payload);
			}

			if (res.status < 200 || res.status >= 300) {
				return {
					ok: false,
					mode: activeBackend.mode,
					error: extractErrorMessage(res.data, `Identifier save failed (HTTP ${res.status})`),
				};
			}

			const parsed = parseAddIdentifierResponse(res.data, trimmed, activeBackend.mode);
			if (parsed.ok && tags.length > 0 && !parsed.duplicate) {
				const alreadyApplied =
					res.data &&
					typeof res.data === "object" &&
					(res.data as { tagsApplied?: unknown }).tagsApplied === true;
				if (!alreadyApplied) {
					await this.applyTagsBestEffort(activeBackend, parsed.key, tags);
				}
			}

			return parsed;
		} catch (err) {
			if (
				!_retried &&
				hadDesktopCache &&
				backend.mode === "desktop" &&
				settings.mode === "auto"
			) {
				this.desktopProbeCache = null;
				return this.saveIdentifier(settings, identifier, options, true);
			}
			return {
				ok: false,
				mode: backend.mode,
				error: err instanceof Error ? err.message : String(err),
			};
		}
	}

	/** Find the library item that already holds this page, by URL or DOI/PMID/arXiv ID. */
	async lookupExistingItem(
		settings: ExtensionSettings,
		query: ExistingItemQuery,
		_retried = false,
	): Promise<ExistingItemMatch | null> {
		const params = new URLSearchParams();
		for (const [name, value] of Object.entries(query)) {
			if (typeof value === "string" && value.trim()) params.set(name, value.trim());
		}
		if (params.size === 0) return null;

		const hadDesktopCache = Boolean(this.desktopProbeCache?.ok);
		let backendMode: BackendMode | undefined;
		try {
			const resolved = await this.resolveBackend(settings);
			if (!resolved.backend) return null;
			backendMode = resolved.backend.mode;
			const lookupPath = `/api/items/lookup?${params.toString()}`;
			let res = await resolved.backend.callApi("GET", lookupPath);
			if (res.status === 404 && resolved.backend.mode === "desktop" && settings.mode === "auto") {
				const native = await this.tryNative(settings.nativeHostName);
				if (native.backend) {
					res = await native.backend.callApi("GET", lookupPath);
				}
			}
			if (res.status < 200 || res.status >= 300) return null;
			return normalizeExistingItem(res.data);
		} catch {
			if (!_retried && hadDesktopCache && backendMode === "desktop" && settings.mode === "auto") {
				this.desktopProbeCache = null;
				return this.lookupExistingItem(settings, query, true);
			}
			return null;
		}
	}

	/** Attach PDF bytes (already fetched in the page, with its cookies) to an existing item. */
	async attachPdfBytes(
		settings: ExtensionSettings,
		parentKey: string,
		pdf: { filename: string; dataBase64: string },
		_retried = false,
	): Promise<AttachPdfBytesResult> {
		const hadDesktopCache = Boolean(this.desktopProbeCache?.ok);
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return {
				ok: false,
				mode: "offline",
				error: resolved.error || "Zinc is unavailable. Open Zinc Desktop or enable the browser library.",
			};
		}
		const backend = resolved.backend;
		try {
			const res = await backend.callApi("POST", "/api/add/file", {
				mode: "imported_file",
				name: pdf.filename,
				contentType: "application/pdf",
				dataBase64: pdf.dataBase64,
				parentKey,
			});
			if (res.status < 200 || res.status >= 300) {
				return {
					ok: false,
					mode: backend.mode,
					error: extractErrorMessage(res.data, `Attaching the PDF failed (HTTP ${res.status})`),
				};
			}
			const attachmentKey = extractCreatedKey(res.data);
			if (!attachmentKey) {
				return {
					ok: false,
					mode: backend.mode,
					error: extractErrorMessage(res.data, "Zinc did not return the attachment key"),
				};
			}
			return { ok: true, attachmentKey, mode: backend.mode };
		} catch (err) {
			if (
				!_retried &&
				hadDesktopCache &&
				backend.mode === "desktop" &&
				settings.mode === "auto"
			) {
				this.desktopProbeCache = null;
				return this.attachPdfBytes(settings, parentKey, pdf, true);
			}
			return {
				ok: false,
				mode: backend.mode,
				error: err instanceof Error ? err.message : String(err),
			};
		}
	}

	/**
	 * Open a stored PDF. Desktop GUI opens it in the app; a headless daemon serves the file over
	 * loopback HTTP; the native host and browser library hand back the bytes.
	 */
	async openAttachment(
		settings: ExtensionSettings,
		itemKey: string,
		attachmentKey: string,
	): Promise<OpenAttachmentResult> {
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return { ok: false, error: resolved.error || "Zinc is unavailable." };
		}
		const backend = resolved.backend;
		const filePath = `/api/attachments/${encodeURIComponent(attachmentKey)}/file`;

		try {
			if (backend.mode === "desktop") {
				const base = `http://127.0.0.1:${settings.desktopPort}`;
				if ((await this.desktopRole(base)) === "gui") {
					const res = await backend.callApi("POST", "/api/ui/reveal", {
						key: itemKey,
						open: true,
						openAttachment: attachmentKey,
					});
					if (res.status >= 200 && res.status < 300) return { ok: true, openedInApp: true };
				}
				if (settings.mode === "auto") {
					const native = await this.tryNative(settings.nativeHostName);
					if (native.backend) {
						if (await this.revealInNativeApp(native.backend, itemKey, true)) {
							return { ok: true, openedInApp: true };
						}
						const file = await native.backend.callBinary(filePath);
						if (file.status >= 200 && file.status < 300) {
							return { ok: true, pdfBase64: encodeBase64(file.body) };
						}
					}
				}
				return { ok: true, openUrl: `${base}${filePath}` };
			}

			if (backend.mode === "native" && (await this.revealInNativeApp(backend, itemKey, true))) {
				return { ok: true, openedInApp: true };
			}

			const file = await backend.callBinary(filePath);
			if (file.status < 200 || file.status >= 300) {
				return { ok: false, error: `Could not read the PDF (HTTP ${file.status})` };
			}
			return { ok: true, pdfBase64: encodeBase64(file.body) };
		} catch (err) {
			return { ok: false, error: err instanceof Error ? err.message : String(err) };
		}
	}

	/**
	 * Show an item (and open its PDF when attached) in the Zinc Desktop app.
	 * Launches Desktop via the native host when Desktop is closed or running as `--serve`.
	 * Falls back to the browser library only when no Desktop or native host is available.
	 */
	async revealItem(
		settings: ExtensionSettings,
		itemKey: string,
		attachmentKey?: string,
	): Promise<RevealItemResult> {
		const openPdf = Boolean(attachmentKey);
		try {
			const resolved = await this.resolveBackend(settings);
			const backend = resolved.backend;
			if (backend?.mode === "desktop") {
				const base = `http://127.0.0.1:${settings.desktopPort}`;
				if ((await this.desktopRole(base)) === "gui") {
					const res = await backend.callApi("POST", "/api/ui/reveal", {
						key: itemKey,
						open: openPdf,
						...(attachmentKey ? { openAttachment: attachmentKey } : {}),
					});
					if (res.status >= 200 && res.status < 300) return { ok: true, openedInApp: true };
				}
				if (settings.mode === "auto") {
					const native = await this.tryNative(settings.nativeHostName);
					if (
						native.backend &&
						(await this.revealInNativeApp(native.backend, itemKey, openPdf, attachmentKey))
					) {
						return { ok: true, openedInApp: true };
					}
				}
			} else if (backend?.mode === "native") {
				if (await this.revealInNativeApp(backend, itemKey, openPdf, attachmentKey)) {
					return { ok: true, openedInApp: true };
				}
			}
		} catch {
			// fall through to opening the library
		}
		return { ok: true, openLibrary: true };
	}

	/** Fetch active Zinc Desktop UI theme tokens (`GET /api/ui/theme`); never throws. */
	async uiTheme(
		settings: ExtensionSettings = DEFAULT_SETTINGS,
	): Promise<CiteRpcResponse<DesktopUiThemeData>> {
		try {
			if (settings.mode === "native" || settings.mode === "browser") {
				return {
					ok: false,
					mode: settings.mode,
					error: "Desktop UI theme is only available when connected to Zinc Desktop.",
				};
			}

			const desktop = await this.tryDesktop(settings.desktopPort);
			if (desktop.backend) {
				const res = await desktop.backend.callApi("GET", "/api/ui/theme");
				if (res.status >= 200 && res.status < 300) {
					const normalized = normalizeDesktopUiThemeData(res.data);
					if (normalized) {
						return { ok: true, mode: "desktop", data: normalized };
					}
				}
				if (
					(res.status === 404 || res.status === 501) &&
					settings.mode === "auto" &&
					settings.desktopPort !== FALLBACK_CONNECTOR_PORT
				) {
					const fallback = await this.callFallbackConnectorHttp("GET", "/api/ui/theme");
					if (fallback.ok) {
						const normalized = normalizeDesktopUiThemeData(fallback.data);
						if (normalized) {
							return { ok: true, mode: "desktop", data: normalized };
						}
					}
				}
				return {
					ok: false,
					mode: "desktop",
					error: extractErrorMessage(res.data, `Desktop theme unavailable (HTTP ${res.status})`),
				};
			}

			if (settings.mode === "auto" && settings.desktopPort !== FALLBACK_CONNECTOR_PORT) {
				const fallback = await this.callFallbackConnectorHttp("GET", "/api/ui/theme");
				if (fallback.ok) {
					const normalized = normalizeDesktopUiThemeData(fallback.data);
					if (normalized) {
						return { ok: true, mode: "desktop", data: normalized };
					}
				}
			}

			return {
				ok: false,
				mode: "offline",
				error: desktop.error || "Zinc Desktop is offline.",
			};
		} catch (err) {
			return {
				ok: false,
				mode: "offline",
				error: err instanceof Error ? err.message : String(err),
			};
		}
	}

	/** Search library items for citation insertion (`GET /api/cite/search`, with `/api/items` fallback on native/browser). */
	async citeSearch(
		settingsOrQuery: ExtensionSettings | string,
		queryOrLimit?: string | number,
		limitArg?: number,
	): Promise<CiteRpcResponse<CiteSearchData>> {
		const isSettingsFirst = typeof settingsOrQuery !== "string";
		const settings: ExtensionSettings = isSettingsFirst ? settingsOrQuery : DEFAULT_SETTINGS;
		const query: string = isSettingsFirst
			? typeof queryOrLimit === "string"
				? queryOrLimit
				: ""
			: settingsOrQuery;
		const rawLimit = isSettingsFirst ? limitArg : (queryOrLimit as number | undefined);
		const limit =
			typeof rawLimit === "number" && Number.isFinite(rawLimit)
				? Math.max(1, Math.min(200, Math.floor(rawLimit)))
				: 20;

		const params = new URLSearchParams();
		params.set("q", query);
		params.set("limit", String(limit));

		const res = await this.callCiteApi(settings, "GET", `/api/cite/search?${params.toString()}`);
		if (res.kind === "ok") {
			return {
				ok: true,
				mode: res.mode,
				data: normalizeCiteSearchData(res.data, query),
			};
		}
		if (res.kind === "local_fallback") {
			const backend = res.backend;
			try {
				const itemsRes = await backend.callApi("GET", `/api/items?${params.toString()}`);
				if (itemsRes.status >= 200 && itemsRes.status < 300) {
					return {
						ok: true,
						mode: backend.mode,
						data: normalizeLibraryItemsToCiteSearchData(itemsRes.data, query),
					};
				}
				return {
					ok: false,
					mode: backend.mode,
					error: extractErrorMessage(
						itemsRes.data,
						`Library search failed (HTTP ${itemsRes.status})`,
					),
				};
			} catch (err) {
				return {
					ok: false,
					mode: backend.mode,
					error: err instanceof Error ? err.message : String(err),
				};
			}
		}
		return res.response;
	}

	/** List installed/bundled CSL citation styles (`GET /api/cite/styles`, with built-in catalog on native/browser). */
	async citeStyles(
		settings: ExtensionSettings = DEFAULT_SETTINGS,
	): Promise<CiteRpcResponse<CiteStylesData>> {
		const res = await this.callCiteApi(settings, "GET", "/api/cite/styles");
		if (res.kind === "ok") {
			return {
				ok: true,
				mode: res.mode,
				data: normalizeCiteStylesData(res.data),
			};
		}
		if (res.kind === "local_fallback") {
			return {
				ok: true,
				mode: res.backend.mode,
				data: {
					styles: BUILTIN_CITE_STYLES.map((s) => ({ ...s })),
				},
			};
		}
		return res.response;
	}

	/** Format citation clusters + bibliography for a document (`POST /api/cite/document`, with local formatter on native/browser). */
	async citeDocument(
		settingsOrPayload: ExtensionSettings | CiteDocumentPayload,
		payloadArg?: CiteDocumentPayload,
	): Promise<CiteRpcResponse<CiteDocumentData>> {
		const isSettingsFirst =
			payloadArg !== undefined ||
			(settingsOrPayload &&
				typeof settingsOrPayload === "object" &&
				"desktopPort" in settingsOrPayload);
		const settings: ExtensionSettings = isSettingsFirst
			? (settingsOrPayload as ExtensionSettings)
			: DEFAULT_SETTINGS;
		const payload: CiteDocumentPayload = isSettingsFirst
			? (payloadArg ?? { style: "apa", citations: [] })
			: (settingsOrPayload as CiteDocumentPayload);

		const wireBody = normalizeCiteDocumentRequest(payload, settings.citeEngine);
		const res = await this.callCiteApi(settings, "POST", "/api/cite/document", wireBody);
		if (res.kind === "ok") {
			return {
				ok: true,
				mode: res.mode,
				data: normalizeCiteDocumentData(res.data, wireBody.style),
			};
		}
		if (res.kind === "local_fallback") {
			const backend = res.backend;
			try {
				const itemsByKey = new Map<string, LocalCiteItemRecord>();
				const missingKeys: string[] = [];

				await Promise.all(
					wireBody.itemKeys.map(async (key) => {
						try {
							const itemRes = await backend.callApi(
								"GET",
								`/api/items/${encodeURIComponent(key)}`,
							);
							if (
								itemRes.status >= 200 &&
								itemRes.status < 300 &&
								itemRes.data &&
								typeof itemRes.data === "object"
							) {
								itemsByKey.set(key, itemRes.data as LocalCiteItemRecord);
								return;
							}
						} catch {
							// fall through to list fallback below
						}
						missingKeys.push(key);
					}),
				);

				if (missingKeys.length > 0) {
					try {
						const listRes = await backend.callApi("GET", "/api/items?limit=200");
						if (listRes.status >= 200 && listRes.status < 300) {
							const list = Array.isArray(listRes.data)
								? listRes.data
								: listRes.data &&
									  typeof listRes.data === "object" &&
									  Array.isArray((listRes.data as { items?: unknown }).items)
									? ((listRes.data as { items: unknown[] }).items)
									: [];
							for (const entry of list) {
								if (!entry || typeof entry !== "object") continue;
								const rec = entry as LocalCiteItemRecord;
								const inner =
									rec.data && typeof rec.data === "object"
										? (rec.data as Record<string, unknown>)
										: (rec as Record<string, unknown>);
								const k = typeof inner.key === "string" ? inner.key.trim() : "";
								if (k && !itemsByKey.has(k)) {
									itemsByKey.set(k, rec);
								}
								const ck =
									(typeof inner.citekey === "string" && inner.citekey.trim()) ||
									(typeof inner.citationKey === "string" && inner.citationKey.trim()) ||
									"";
								if (ck && !itemsByKey.has(ck)) {
									itemsByKey.set(ck, rec);
								}
							}
						}
					} catch {
						// proceed with items we already resolved
					}
				}

				const formatted = formatCitationDocumentLocal(itemsByKey, {
					style: wireBody.style,
					locale: wireBody.locale,
					format: wireBody.format,
					wantBibliography: wireBody.wantBibliography,
					clusters: wireBody.clusters as Array<{ id?: string; items: GdocsCiteItem[] }>,
					itemKeys: wireBody.itemKeys,
				});
				return {
					ok: true,
					mode: backend.mode,
					data: formatted,
				};
			} catch (err) {
				return {
					ok: false,
					mode: backend.mode,
					error: err instanceof Error ? err.message : String(err),
				};
			}
		}
		return res.response;
	}

	/**
	 * Render a live citation & bibliography preview using two built-in realistic
	 * sample academic items. Tries Zinc Desktop's `POST /api/cite/document` first
	 * for live `citeproc-rs` / `citeproc-js` / `hayagriva` rendering, and falls
	 * back immediately to `formatCitationDocumentLocal` when Desktop is offline
	 * or the extension is configured for Native Host / Browser Library mode.
	 */
	async citePreview(
		settings: ExtensionSettings = DEFAULT_SETTINGS,
		style?: string,
		engine?: CiteEngineChoice,
		locale?: string,
		refType?: CitePreviewRefType,
	): Promise<CiteRpcResponse<CiteDocumentData>> {
		const normalizedStyle =
			typeof style === "string" && style.trim().length > 0
				? style.trim()
				: settings.citeStyle?.trim() || DEFAULT_SETTINGS.citeStyle;
		const effectiveEngine: CiteEngineChoice = engine ?? settings.citeEngine ?? "auto";
		const concreteEngine = normalizeConcreteCiteEngine(effectiveEngine);
		const normalizedRefType = normalizePreviewRefType(refType);

		const wireBody = normalizeCiteDocumentRequest(
			{
				style: normalizedStyle,
				...(typeof locale === "string" && locale.trim() ? { locale: locale.trim() } : {}),
				...(concreteEngine ? { engine: concreteEngine } : {}),
				format: "html",
				wantBibliography: true,
				items: getPreviewSampleItems(normalizedRefType),
				clusters: getPreviewSampleClusters(normalizedRefType),
			},
			effectiveEngine,
		);

		if (settings.mode !== "native" && settings.mode !== "browser") {
			try {
				const desktop = await this.tryDesktop(settings.desktopPort);
				if (desktop.backend) {
					const res = await desktop.backend.callApi("POST", "/api/cite/document", wireBody);
					if (res.status >= 200 && res.status < 300) {
						const data = normalizeCiteDocumentData(res.data, normalizedStyle);
						if (data.citations.length > 0 || data.bibliography.length > 0) {
							return { ok: true, mode: "desktop", data };
						}
					}
				} else if (
					settings.mode === "auto" &&
					settings.desktopPort !== FALLBACK_CONNECTOR_PORT
				) {
					const fallback = await this.callFallbackConnectorHttp(
						"POST",
						"/api/cite/document",
						wireBody,
					);
					if (fallback.ok) {
						const data = normalizeCiteDocumentData(fallback.data, normalizedStyle);
						if (data.citations.length > 0 || data.bibliography.length > 0) {
							return { ok: true, mode: "desktop", data };
						}
					}
				}
			} catch {
				// Fall through to zero-latency built-in preview formatter
			}
		}

		const localData = formatCitationPreviewLocal(normalizedStyle, locale, normalizedRefType);
		const fallbackMode: TransportMode =
			settings.mode === "native" || settings.mode === "browser" ? settings.mode : "offline";
		return {
			ok: true,
			mode: fallbackMode,
			data: localData,
		};
	}

	private async callCiteApi(
		settings: ExtensionSettings,
		method: string,
		path: string,
		body?: unknown,
		_retried = false,
	): Promise<
		| { kind: "ok"; mode: TransportMode; data: unknown }
		| { kind: "local_fallback"; backend: ActiveBackend }
		| { kind: "error"; response: { ok: false; error: string; mode?: TransportMode } }
	> {
		const hadDesktopCache = Boolean(this.desktopProbeCache?.ok);
		const resolved = await this.resolveBackend(settings);

		if (resolved.backend) {
			const backend = resolved.backend;
			try {
				const res = await backend.callApi(method, path, body);
				if (res.status >= 200 && res.status < 300) {
					return { kind: "ok", mode: backend.mode, data: res.data };
				}
				// When the active backend is Native Host (`zinc-host`) or Browser Library (`zn-core-wasm`)
				// and does not mount `/api/cite/*` (404/501), fall back to `/api/items` + local formatting
				// on THAT SAME backend so all 3 backends work seamlessly.
				if (
					(res.status === 404 || res.status === 501) &&
					(backend.mode === "native" || backend.mode === "browser")
				) {
					return { kind: "local_fallback", backend };
				}
				return {
					kind: "error",
					response: {
						ok: false,
						mode: backend.mode,
						error: extractErrorMessage(res.data, `Citation request failed (HTTP ${res.status})`),
					},
				};
			} catch (err) {
				if (
					!_retried &&
					hadDesktopCache &&
					backend.mode === "desktop" &&
					settings.mode === "auto"
				) {
					this.desktopProbeCache = null;
					return this.callCiteApi(settings, method, path, body, true);
				}
				return {
					kind: "error",
					response: {
						ok: false,
						mode: backend.mode,
						error: err instanceof Error ? err.message : String(err),
					},
				};
			}
		}

		// When the configured port is unreachable in auto mode, also check Zinc Desktop's
		// local connector port (127.0.0.1:23119) before reporting offline.
		if (settings.mode === "auto" && settings.desktopPort !== FALLBACK_CONNECTOR_PORT) {
			const fallback = await this.callFallbackConnectorHttp(method, path, body);
			if (fallback.ok) {
				return { kind: "ok", mode: fallback.mode ?? "desktop", data: fallback.data };
			}
		}

		return {
			kind: "error",
			response: {
				ok: false,
				mode: "offline",
				error:
					resolved.error ||
					"Zinc is offline. Open Zinc Desktop, start the Background Host, or enable the Browser Library.",
			},
		};
	}

	private async callFallbackConnectorHttp(
		method: string,
		path: string,
		body?: unknown,
	): Promise<CiteRpcResponse<unknown>> {
		const url = `http://127.0.0.1:${FALLBACK_CONNECTOR_PORT}${path}`;
		const res = await this.fetchWithTimeout(
			url,
			{
				method,
				headers: {
					Accept: "application/json",
					...(body !== undefined ? { "Content-Type": "application/json" } : {}),
				},
				...(body !== undefined ? { body: JSON.stringify(body) } : {}),
			},
			this.desktopHealthTimeoutMs,
		);
		if (!res.ok || !res.response) {
			return { ok: false, mode: "offline", error: res.error || "unreachable" };
		}
		const data = await parseFetchBody(res.response);
		if (res.response.status < 200 || res.response.status >= 300) {
			return {
				ok: false,
				mode: "desktop",
				error: extractErrorMessage(data, `HTTP ${res.response.status}`),
			};
		}
		return { ok: true, mode: "desktop", data };
	}

	/** `"gui"` when the Desktop on this port is the interactive app, not a `--serve` daemon. */
	private async desktopRole(baseUrl: string): Promise<string | undefined> {
		const res = await this.fetchWithTimeout(
			`${baseUrl}/api/internal/role`,
			{ method: "GET", headers: { Accept: "application/json" } },
			this.desktopHealthTimeoutMs,
		);
		if (!res.ok || !res.response || res.response.status < 200 || res.response.status >= 300) {
			return undefined;
		}
		const body = await parseFetchBody(res.response);
		if (body && typeof body === "object" && "role" in body && typeof body.role === "string") {
			return body.role;
		}
		return undefined;
	}

	private async revealInNativeApp(
		backend: ActiveBackend,
		itemKey: string,
		open: boolean,
		attachmentKey?: string,
	): Promise<boolean> {
		if (!backend.callMethod) return false;
		try {
			const res = await backend.callMethod("revealInApp", "POST", {
				key: itemKey,
				open,
				...(attachmentKey ? { openAttachment: attachmentKey } : {}),
			});
			return res.status >= 200 && res.status < 300;
		} catch {
			return false;
		}
	}

	private async savePageViaConnectorSaveItems(
		backend: ActiveBackend,
		page: CapturedPage,
		collectionKey: string,
		tags: string[],
	): Promise<SaveResult> {
		if (!backend.callMethod) {
			return { ok: false, mode: backend.mode, error: "Browser library save endpoint unavailable" };
		}
		const sessionID = `zn-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
		const itemPayload = extractFallbackItemFromHtml(page, tags);
		const fallbackItemType =
			typeof itemPayload.itemType === "string" ? itemPayload.itemType : undefined;
		const favIconUrl = page.favIconUrl?.trim();
		const res = await backend.callMethod("saveItems", "POST", {
			sessionID,
			uri: page.url,
			items: [itemPayload],
			...(favIconUrl ? { favIconUrl } : {}),
		});
		if (res.status < 200 || res.status >= 300) {
			return {
				ok: false,
				mode: backend.mode,
				error: extractErrorMessage(res.data, `Browser save failed (HTTP ${res.status})`),
			};
		}
		if (collectionKey) {
			await backend
				.callMethod("updateSession", "POST", {
					sessionID,
					target: `C${collectionKey}`,
					tags: tags.join(", "),
				})
				.catch(() => { });
		}
		const sessionRes = await backend
			.callMethod("sessionItems", "POST", { sessionID })
			.catch(() => null);
		let key = sessionID;
		let title =
			typeof itemPayload.title === "string" && itemPayload.title
				? itemPayload.title
				: page.title || page.url;
		let itemType = fallbackItemType;
		if (sessionRes && sessionRes.status >= 200 && sessionRes.status < 300 && sessionRes.data) {
			const items = Array.isArray((sessionRes.data as { items?: unknown }).items)
				? ((sessionRes.data as { items: unknown[] }).items)
				: Array.isArray(sessionRes.data)
					? sessionRes.data
					: [];
			if (items.length > 0) {
				const first = extractItemFields(items[0]);
				if (first.key) key = first.key;
				if (first.title) title = first.title;
				if (first.itemType) itemType = first.itemType;
			}
		}
		return {
			ok: true,
			key,
			title,
			...(itemType ? { itemType } : {}),
			mode: backend.mode,
		};
	}

	private async applyTagsBestEffort(
		backend: ActiveBackend,
		itemKey: string,
		tags: string[],
	): Promise<void> {
		try {
			await backend.callApi(
				"POST",
				`/api/items/${encodeURIComponent(itemKey)}/tags`,
				{ tags },
			);
		} catch {
			// non-fatal: item is already saved
		}
	}

	private async resolveBackend(
		settings: ExtensionSettings,
	): Promise<{ backend?: ActiveBackend; error?: string }> {
		const order: Array<Exclude<TransportMode, "offline">> =
			settings.mode === "desktop"
				? ["desktop"]
				: settings.mode === "native"
					? ["native"]
					: settings.mode === "browser"
						? ["browser"]
						: ["desktop", "native", "browser"];

		const errors: string[] = [];

		for (const tier of order) {
			if (tier === "desktop") {
				const result = await this.tryDesktop(settings.desktopPort);
				if (result.backend) return { backend: result.backend };
				if (result.error) errors.push(`Desktop: ${result.error}`);
			} else if (tier === "native") {
				const result = await this.tryNative(settings.nativeHostName);
				if (result.backend) return { backend: result.backend };
				if (result.error) errors.push(`Native host: ${result.error}`);
			} else if (tier === "browser") {
				const result = await this.tryBrowser();
				if (result.backend) return { backend: result.backend };
				if (result.error) errors.push(`Browser library: ${result.error}`);
			}
		}

		return {
			error:
				errors.length > 0
					? errors.join(" | ")
					: "No Zinc backend available",
		};
	}

	private async tryDesktop(
		port: number,
	): Promise<{ backend?: ActiveBackend; error?: string }> {
		const baseUrl = `http://127.0.0.1:${port}`;
		const now = Date.now();
		if (
			this.desktopProbeCacheTtlMs > 0 &&
			this.desktopProbeCache &&
			this.desktopProbeCache.port === port &&
			now - this.desktopProbeCache.checkedAt < this.desktopProbeCacheTtlMs
		) {
			if (!this.desktopProbeCache.ok) {
				return { error: this.desktopProbeCache.error || "unreachable" };
			}
			return { backend: this.makeDesktopBackend(baseUrl, this.desktopProbeCache.version) };
		}

		let desktopVersion: string | undefined;
		let winningPath: "/api/health" | "/connector/ping" | undefined;
		const preferredPath =
			this.desktopProbeCache?.port === port ? this.desktopProbeCache.healthPath : undefined;

		if (preferredPath === "/connector/ping") {
			const pingRes = await this.fetchWithTimeout(
				`${baseUrl}/connector/ping`,
				{ method: "GET", headers: { Accept: "application/json" } },
				this.desktopHealthTimeoutMs,
			);
			if (!pingRes.ok || !pingRes.response || pingRes.response.status < 200 || pingRes.response.status >= 300) {
				const err = pingRes.error || `HTTP ${pingRes.response?.status ?? 0}`;
				this.desktopProbeCache = { port, ok: false, error: err, checkedAt: Date.now() };
				return { error: err };
			}
			const body = await parseFetchBody(pingRes.response);
			if (body && typeof body === "object" && typeof (body as { version?: unknown }).version === "string") {
				desktopVersion = (body as { version: string }).version;
			}
			winningPath = "/connector/ping";
		} else {
			const healthRes = await this.fetchWithTimeout(
				`${baseUrl}/api/health`,
				{ method: "GET", headers: { Accept: "application/json" } },
				this.desktopHealthTimeoutMs,
			);
			if (healthRes.ok && healthRes.response) {
				if (healthRes.response.status >= 200 && healthRes.response.status < 300) {
					const body = await parseFetchBody(healthRes.response);
					if (body && typeof body === "object" && typeof (body as { version?: unknown }).version === "string") {
						desktopVersion = (body as { version: string }).version;
					}
					winningPath = "/api/health";
				} else if (healthRes.response.status === 404) {
					// Current Zinc Desktop serves `/connector/ping` for health checks.
					const pingRes = await this.fetchWithTimeout(
						`${baseUrl}/connector/ping`,
						{ method: "GET", headers: { Accept: "application/json" } },
						this.desktopHealthTimeoutMs,
					);
					if (!pingRes.ok || !pingRes.response || pingRes.response.status < 200 || pingRes.response.status >= 300) {
						const err = pingRes.error || `HTTP ${pingRes.response?.status ?? 0}`;
						this.desktopProbeCache = { port, ok: false, error: err, checkedAt: Date.now() };
						return { error: err };
					}
					const body = await parseFetchBody(pingRes.response);
					if (body && typeof body === "object" && typeof (body as { version?: unknown }).version === "string") {
						desktopVersion = (body as { version: string }).version;
					}
					winningPath = "/connector/ping";
				} else {
					const err = `HTTP ${healthRes.response.status}`;
					this.desktopProbeCache = { port, ok: false, error: err, checkedAt: Date.now() };
					return { error: err };
				}
			} else {
				const err = healthRes.error || "unreachable";
				this.desktopProbeCache = { port, ok: false, error: err, checkedAt: Date.now() };
				return { error: err };
			}
		}

		this.desktopProbeCache = {
			port,
			ok: true,
			version: desktopVersion,
			healthPath: winningPath,
			checkedAt: Date.now(),
		};
		return { backend: this.makeDesktopBackend(baseUrl, desktopVersion) };
	}

	private makeDesktopBackend(baseUrl: string, desktopVersion?: string): ActiveBackend {
		const invalidateOnNetworkError = async <T>(fn: () => Promise<T>): Promise<T> => {
			try {
				return await fn();
			} catch (err) {
				this.desktopProbeCache = null;
				throw err;
			}
		};
		return {
			mode: "desktop",
			desktopVersion,
			callApi: (method, path, body) =>
				invalidateOnNetworkError(async () => {
					const init: RequestInit = {
						method,
						headers: {
							Accept: "application/json",
							...(body !== undefined ? { "Content-Type": "application/json" } : {}),
						},
						...(body !== undefined ? { body: JSON.stringify(body) } : {}),
					};
					const res = await this.fetchFn(`${baseUrl}${path}`, init);
					return {
						status: res.status,
						data: await parseFetchBody(res),
					};
				}),
			callBinary: (path) =>
				invalidateOnNetworkError(async () => {
					const res = await this.fetchFn(`${baseUrl}${path}`, { method: "GET" });
					return { status: res.status, body: new Uint8Array(await res.arrayBuffer()) };
				}),
			callMethod: (methodName, httpMethod, body) =>
				invalidateOnNetworkError(async () => {
					const init: RequestInit = {
						method: httpMethod,
						headers: {
							Accept: "application/json",
							"X-Zotero-Connector-API-Version": "3",
							...(body !== undefined ? { "Content-Type": "application/json" } : {}),
						},
						...(body !== undefined ? { body: JSON.stringify(body) } : {}),
					};
					const res = await this.fetchFn(`${baseUrl}/connector/${methodName}`, init);
					return {
						status: res.status,
						data: await parseFetchBody(res),
					};
				}),
		};
	}

	private async tryNative(
		rawHostName: string,
	): Promise<{ backend?: ActiveBackend; error?: string }> {
		const hostName = normalizeNativeHostName(rawHostName || "") || DEFAULT_NATIVE_HOST_NAME;
		try {
			if (
				this.nativeClient &&
				this.nativeClient.hostName === hostName &&
				this.nativeClient.client.isConnected()
			) {
				return {
					backend: this.makePortBackend(
						"native",
						this.nativeClient.client,
						this.nativeClient.version,
					),
				};
			}

			if (this.nativeClient) {
				this.nativeClient.client.close();
				this.nativeClient = null;
			}

			const port = this.connectNativeFn(hostName);
			const client = new FramedPortClient(port, {
				defaultTimeoutMs: this.portRequestTimeoutMs,
			});
			client.onDisconnect(() => {
				if (this.nativeClient?.client === client) {
					this.nativeClient = null;
				}
			});

			const hello = await client.hello(this.helloTimeoutMs);
			this.nativeClient = { hostName, client, version: hello.version || undefined };
			return {
				backend: this.makePortBackend("native", client, hello.version || undefined),
			};
		} catch (err) {
			if (this.nativeClient) {
				this.nativeClient.client.close();
				this.nativeClient = null;
			}
			return { error: err instanceof Error ? err.message : String(err) };
		}
	}

	private async tryBrowser(): Promise<{ backend?: ActiveBackend; error?: string }> {
		try {
			if (this.browserClient && this.browserClient.client.isConnected()) {
				return {
					backend: this.makePortBackend(
						"browser",
						this.browserClient.client,
						this.browserClient.version,
					),
				};
			}

			await this.ensureBrowserDbFn();
			const port = this.connectBrowserDbFn();
			const client = new FramedPortClient(port, {
				defaultTimeoutMs: this.portRequestTimeoutMs,
			});
			client.onDisconnect(() => {
				if (this.browserClient?.client === client) {
					this.browserClient = null;
				}
			});

			const hello = await client.hello(this.helloTimeoutMs);
			this.browserClient = { client, version: hello.version || undefined };
			return {
				backend: this.makePortBackend("browser", client, hello.version || undefined),
			};
		} catch (err) {
			if (this.browserClient) {
				this.browserClient.client.close();
				this.browserClient = null;
			}
			return { error: err instanceof Error ? err.message : String(err) };
		}
	}

	private makePortBackend(
		mode: "native" | "browser",
		client: FramedPortClient,
		version?: string,
	): ActiveBackend {
		const parsePortResponse = (status: number, body: Uint8Array): HttpCallResult => {
			if (body.byteLength === 0) return { status, data: null };
			const text = decodeUtf8(body);
			try {
				return { status, data: JSON.parse(text) };
			} catch {
				return { status, data: text };
			}
		};

		return {
			mode,
			desktopVersion: version,
			callApi: async (method, path, body) => {
				const res = await client.request({
					method: "api",
					http: method,
					path,
					headers: { Accept: "application/json" },
					...(body !== undefined ? { json: body } : {}),
					timeoutMs: this.portRequestTimeoutMs,
				});
				return parsePortResponse(res.status, res.body);
			},
			callBinary: async (path) => {
				const res = await client.request({
					method: "api",
					http: "GET",
					path,
					timeoutMs: this.portRequestTimeoutMs,
				});
				return { status: res.status, body: res.body };
			},
			callMethod: async (method, http, body) => {
				const res = await client.request({
					method,
					http,
					headers: { Accept: "application/json" },
					...(body !== undefined ? { json: body } : {}),
					timeoutMs: this.portRequestTimeoutMs,
				});
				return parsePortResponse(res.status, res.body);
			},
		};
	}

	private async fetchWithTimeout(
		url: string,
		init: RequestInit,
		timeoutMs: number,
	): Promise<{ ok: boolean; response?: Response; error?: string }> {
		const controller = new AbortController();
		const timer = setTimeout(() => controller.abort(), timeoutMs);
		try {
			const response = await this.fetchFn(url, {
				...init,
				signal: controller.signal,
			});
			return { ok: true, response };
		} catch (err) {
			if (err instanceof ProtocolError) {
				return { ok: false, error: err.message };
			}
			const isAbort =
				err instanceof Error &&
				(err.name === "AbortError" || /abort/i.test(err.message));
			return {
				ok: false,
				error: isAbort
					? `Timed out after ${timeoutMs}ms`
					: err instanceof Error
						? err.message
						: String(err),
			};
		} finally {
			clearTimeout(timer);
		}
	}
}
