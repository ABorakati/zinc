// SPDX-License-Identifier: Apache-2.0

import {
	cleanPdfTitleFromUrl,
	extractHintsFromPdfBytes,
	lookupMetadataByIdentifierString,
	lookupMetadataForPdfHints,
	type PdfInspectHints,
	type ResolvedPdfMetadata,
} from "./pdf_metadata.ts";
import {
	FramedPortClient,
	ProtocolError,
	decodeBase64,
	decodeUtf8,
	encodeBase64,
} from "./protocol.ts";
import {
	DEFAULT_NATIVE_HOST_NAME,
	normalizeNativeHostName,
	type CapturedPage,
	type CollectionSummary,
	type ExistingItemMatch,
	type ExistingPdfAttachment,
	type ExtensionSettings,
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
	/** Called when the transport acquires a Zinc Desktop access token (via native host or pairing). */
	onApiToken?: (token: string) => void | Promise<void>;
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

export interface RetrieveMetadataResult {
	ok: boolean;
	mode: TransportMode;
	found: number;
	failed: number;
	parentKey?: string;
	title?: string;
	itemType?: string;
	error?: string;
}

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
	private readonly onApiTokenFn?: (token: string) => void | Promise<void>;
	private readonly desktopHealthTimeoutMs: number;
	private readonly helloTimeoutMs: number;
	private readonly portRequestTimeoutMs: number;

	private nativeClient: { hostName: string; client: FramedPortClient; version?: string } | null =
		null;
	private browserClient: { client: FramedPortClient; version?: string } | null = null;
	private acquiredDesktopToken: string | null = null;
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
		this.onApiTokenFn = deps.onApiToken;
		this.helloTimeoutMs = deps.helloTimeoutMs ?? DEFAULT_HELLO_TIMEOUT_MS;
		this.portRequestTimeoutMs =
			deps.portRequestTimeoutMs ?? DEFAULT_PORT_REQUEST_TIMEOUT_MS;
		// Cache Desktop reachability briefly in production; custom mocked fetch in unit tests stays uncached unless opted in.
		this.desktopProbeCacheTtlMs = deps.fetch ? 0 : 4_000;
	}

	dispose(): void {
		this.desktopProbeCache = null;
		this.acquiredDesktopToken = null;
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
		let backendMode: TransportMode | undefined;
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
	 * Save a direct PDF opened in the browser: uploads the PDF bytes first, extracts text and
	 * scholarly identifiers (`retrieve-metadata` on Desktop/Native, or `inspect-pdf` + Crossref/arXiv
	 * lookup in Browser-only mode), creates/deduplicates the bibliographic parent item, and attaches
	 * the PDF under it (falling back to a `document` item with clean title, never a bare `webpage`).
	 */
	async saveDirectPdf(
		settings: ExtensionSettings,
		pdf: { url: string; title?: string; filename: string; dataBase64: string },
		options: SaveOptions = {},
		_retried = false,
	): Promise<SaveResult> {
		const hadDesktopCache = Boolean(this.desktopProbeCache?.ok);
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return {
				ok: false,
				mode: "offline",
				error:
					resolved.error || "Zinc is unavailable. Open Zinc Desktop or enable the browser library.",
			};
		}

		const backend = resolved.backend;
		const collectionKey = (
			options.collectionKey !== undefined
				? options.collectionKey
				: (settings.defaultCollectionKey ?? "")
		).trim();
		const tags = normalizeTags(options.tags);

		try {
			// 1. Upload the PDF as a standalone stored attachment first.
			const uploadRes = await backend.callApi("POST", "/api/add/file", {
				mode: "imported_file",
				name: pdf.filename,
				contentType: "application/pdf",
				dataBase64: pdf.dataBase64,
				...(collectionKey ? { collectionKey } : {}),
			});
			if (uploadRes.status < 200 || uploadRes.status >= 300) {
				return {
					ok: false,
					mode: backend.mode,
					error: extractErrorMessage(uploadRes.data, `Uploading PDF failed (HTTP ${uploadRes.status})`),
				};
			}
			const attachmentKey = extractCreatedKey(uploadRes.data);
			if (!attachmentKey) {
				return {
					ok: false,
					mode: backend.mode,
					error: extractErrorMessage(uploadRes.data, "Zinc did not return the attachment key"),
				};
			}

			// 2. Desktop: run full Rust core metadata retrieval (Crossref / arXiv / Open Library).
			// Native host (`zinc-host`) runs with outbound HTTP disabled, so it goes straight to
			// PDF inspection + browser-side scholarly lookup below.
			if (backend.mode === "desktop") {
				const metaRes = await backend
					.callApi("POST", "/api/add/retrieve-metadata", {
						attachmentKeys: [attachmentKey],
						rename: true,
						autoTag: true,
					})
					.catch(() => null);

				if (metaRes && metaRes.status >= 200 && metaRes.status < 300 && metaRes.data && typeof metaRes.data === "object") {
					const body = metaRes.data as {
						results?: Array<{ status?: unknown; itemKey?: unknown }>;
						items?: unknown[];
					};
					const firstRes = Array.isArray(body.results) ? body.results[0] : undefined;
					const status = typeof firstRes?.status === "string" ? firstRes.status : "";
					const parentKey = typeof firstRes?.itemKey === "string" ? firstRes.itemKey.trim() : "";
					if ((status === "retrieved" || status === "existing") && parentKey) {
						const itemObj = Array.isArray(body.items) ? body.items[0] : undefined;
						const extracted = extractItemFields(itemObj);
						const duplicate = status === "existing";
						if (tags.length > 0) {
							await this.applyTagsBestEffort(backend, parentKey, tags);
						}
						// Preserve the PDF URL on the parent if it has no URL yet.
						if (pdf.url && !duplicate) {
							const existingUrl =
								itemObj &&
								typeof itemObj === "object" &&
								typeof ((itemObj as { data?: { url?: unknown } }).data?.url ??
									(itemObj as { url?: unknown }).url) === "string"
									? String(
											(itemObj as { data?: { url?: unknown } }).data?.url ??
												(itemObj as { url?: unknown }).url,
										).trim()
									: "";
							if (!existingUrl) {
								await this.patchItemWithFallback(settings, backend, parentKey, {
									url: pdf.url,
								}).catch(() => {});
							}
						}
						return {
							ok: true,
							key: parentKey,
							title: extracted.title || cleanPdfTitleFromUrl(pdf.url, pdf.filename),
							itemType: extracted.itemType || "journalArticle",
							duplicate,
							mode: backend.mode,
							pdfUrl: pdf.url,
							pdfAttached: true,
							pdfAttachmentKey: attachmentKey,
						};
					}
				}
			}

			// 3. Inspect PDF text/identifiers (active backend first, then local WASM hayro / bytes fallback).
			const hints = await this.inspectPdfHintsBestEffort(backend, attachmentKey, pdf.dataBase64);

			// 4. Browser-only (or Desktop fallback): resolve scholarly metadata over HTTPS via Crossref/arXiv.
			const enriched: ResolvedPdfMetadata | null = await lookupMetadataForPdfHints(
				hints,
				pdf.url,
				this.fetchFn,
			);

			const fallbackTitle =
				(hints?.titleGuess?.trim() ? hints.titleGuess.trim() : "") ||
				cleanPdfTitleFromUrl(pdf.url, pdf.filename);
			const finalItemType = enriched?.itemType || "document";
			const finalTitle = enriched?.title || fallbackTitle;

			// 5. Build metadata payload & create parent item (passing full data atomically + PATCH fallback for older hosts).
			const patch: Record<string, unknown> = enriched
				? this.buildMetadataPatch(enriched, pdf.url)
				: {
						itemType: finalItemType,
						title: finalTitle,
						...(pdf.url ? { url: pdf.url } : {}),
					};

			const parentRes = await backend.callApi("POST", "/api/add/create-parent", {
				itemKey: attachmentKey,
				itemType: finalItemType,
				title: finalTitle,
				data: patch,
			});

			let parentKey = "";
			if (parentRes.status >= 200 && parentRes.status < 300 && parentRes.data && typeof parentRes.data === "object") {
				const pr = parentRes.data as { parent?: unknown; parentKey?: unknown };
				parentKey =
					(typeof pr.parentKey === "string" && pr.parentKey.trim()) ||
					extractCreatedKey(pr.parent) ||
					extractCreatedKey(parentRes.data) ||
					"";
			}

			if (!parentKey) {
				// Standalone PDF fallback: still saved as PDF attachment with full file stored!
				return {
					ok: true,
					key: attachmentKey,
					title: finalTitle,
					itemType: "attachment",
					mode: backend.mode,
					pdfUrl: pdf.url,
					pdfAttached: true,
					pdfAttachmentKey: attachmentKey,
				};
			}

			// 6. Populate full bibliographic fields + source URL on the created parent item
			// (required for older backends whose create-parent ignores `title`/`data`).
			await this.patchItemWithFallback(settings, backend, parentKey, patch).catch(() => {});

			if (tags.length > 0) {
				await this.applyTagsBestEffort(backend, parentKey, tags);
			}

			return {
				ok: true,
				key: parentKey,
				title: finalTitle,
				itemType: finalItemType,
				mode: backend.mode,
				pdfUrl: pdf.url,
				pdfAttached: true,
				pdfAttachmentKey: attachmentKey,
			};
		} catch (err) {
			if (
				!_retried &&
				hadDesktopCache &&
				backend.mode === "desktop" &&
				settings.mode === "auto"
			) {
				this.desktopProbeCache = null;
				return this.saveDirectPdf(settings, pdf, options, true);
			}
			return {
				ok: false,
				mode: backend.mode,
				error: err instanceof Error ? err.message : String(err),
			};
		}
	}

	/**
	 * Inspect a PDF attachment's text/identifiers via the active backend's `/api/add/inspect-pdf`,
	 * falling back to our bundled Browser WASM (`hayro`) and pure-TS PDF XMP/Info inspection so
	 * older Native Hosts or Desktop builds still extract DOIs, arXiv IDs, and titles reliably.
	 */
	private async inspectPdfHintsBestEffort(
		backend: ActiveBackend,
		attachmentKey: string,
		dataBase64?: string,
	): Promise<PdfInspectHints | null> {
		let hints: PdfInspectHints | null = null;
		const inspectRes = await backend
			.callApi("POST", "/api/add/inspect-pdf", { attachmentKey })
			.catch(() => null);
		if (
			inspectRes &&
			inspectRes.status >= 200 &&
			inspectRes.status < 300 &&
			inspectRes.data &&
			typeof inspectRes.data === "object"
		) {
			hints = inspectRes.data as PdfInspectHints;
		}
		const hasUsefulHints = (h: PdfInspectHints | null): boolean =>
			Boolean(h && ((h.identifiers && h.identifiers.length > 0) || (h.titleGuess && h.titleGuess.trim())));
		if (hasUsefulHints(hints)) {
			return hints;
		}

		// Obtain raw PDF bytes either from the caller (direct PDF save) or from the backend file route.
		let b64 = dataBase64;
		let rawBytes: Uint8Array | null = null;
		if (!b64) {
			const bin = await backend
				.callBinary(`/api/attachments/${encodeURIComponent(attachmentKey)}/file`)
				.catch(() => null);
			if (bin && bin.status >= 200 && bin.status < 300 && bin.body.byteLength > 0) {
				rawBytes = bin.body;
				b64 = encodeBase64(bin.body);
			}
		}

		// Try bundled Browser WASM `hayro` extraction when active backend didn't support inspect-pdf.
		if (b64 && backend.mode !== "browser") {
			const browserRes = await this.tryBrowser().catch(() => ({ backend: undefined }));
			if (browserRes.backend) {
				const wasmInspect = await browserRes.backend
					.callApi("POST", "/api/add/inspect-pdf", { dataBase64: b64 })
					.catch(() => null);
				if (
					wasmInspect &&
					wasmInspect.status >= 200 &&
					wasmInspect.status < 300 &&
					wasmInspect.data &&
					typeof wasmInspect.data === "object"
				) {
					const wasmHints = wasmInspect.data as PdfInspectHints;
					if (hasUsefulHints(wasmHints)) {
						return wasmHints;
					}
				}
			}
		}

		// Final fallback: pure-TS XMP / PDF /Info / ASCII identifier scan.
		if (!rawBytes && b64) {
			try {
				rawBytes = decodeBase64(b64);
			} catch {
				rawBytes = null;
			}
		}
		if (rawBytes && rawBytes.byteLength > 0) {
			const rawHints = extractHintsFromPdfBytes(rawBytes);
			if (hasUsefulHints(rawHints)) {
				return rawHints;
			}
		}

		return hints;
	}

	/**
	 * PATCH `/api/items/:key` with `{ data: patch }`, falling back to Native Host in `auto` mode
	 * if an older running Desktop HTTP server rejects cross-origin `PATCH` with HTTP 403.
	 */
	private async patchItemWithFallback(
		settings: ExtensionSettings,
		backend: ActiveBackend,
		itemKey: string,
		patch: Record<string, unknown>,
	): Promise<HttpCallResult> {
		const path = `/api/items/${encodeURIComponent(itemKey)}`;
		const body = { data: patch };
		let res = await backend.callApi("PATCH", path, body);
		if (res.status === 403 && backend.mode === "desktop" && settings.mode === "auto") {
			const native = await this.tryNative(settings.nativeHostName).catch(() => ({
				backend: undefined,
			}));
			if (native.backend) {
				res = await native.backend.callApi("PATCH", path, body);
			}
		}
		return res;
	}

	/**
	 * Build a PATCH payload from resolved scholarly metadata.
	 */
	private buildMetadataPatch(
		enriched: ResolvedPdfMetadata,
		fallbackUrl?: string,
	): Record<string, unknown> {
		const patch: Record<string, unknown> = {
			itemType: enriched.itemType,
			title: enriched.title,
		};
		const url = enriched.url || fallbackUrl;
		if (url) patch.url = url;
		if (enriched.creators && enriched.creators.length > 0) patch.creators = enriched.creators;
		if (enriched.publicationTitle) patch.publicationTitle = enriched.publicationTitle;
		if (enriched.date) patch.date = enriched.date;
		if (enriched.volume) patch.volume = enriched.volume;
		if (enriched.issue) patch.issue = enriched.issue;
		if (enriched.pages) patch.pages = enriched.pages;
		if (enriched.DOI) patch.DOI = enriched.DOI;
		if (enriched.ISSN) patch.ISSN = enriched.ISSN;
		if (enriched.ISBN) patch.ISBN = enriched.ISBN;
		if (enriched.publisher) patch.publisher = enriched.publisher;
		if (enriched.abstractNote) patch.abstractNote = enriched.abstractNote;
		if (enriched.extra) patch.extra = enriched.extra;
		return patch;
	}

	/**
	 * Retrieve bibliographic metadata for one or more standalone PDF attachments across all
	 * backends (Desktop HTTP, Native Host, or Browser OPFS WASM), creating parent items and
	 * reparenting each PDF under its parent.
	 */
	async retrieveMetadataForAttachments(
		settings: ExtensionSettings,
		attachmentKeys: string[],
	): Promise<RetrieveMetadataResult> {
		const keys = Array.from(
			new Set(attachmentKeys.map((k) => String(k ?? "").trim()).filter(Boolean)),
		);
		if (keys.length === 0) {
			return { ok: false, mode: "offline", found: 0, failed: 0, error: "No PDF attachments specified." };
		}

		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return {
				ok: false,
				mode: "offline",
				found: 0,
				failed: keys.length,
				error: resolved.error || "Zinc is unavailable. Open Zinc Desktop or enable the browser library.",
			};
		}

		const backend = resolved.backend;
		let found = 0;
		let failed = 0;
		let lastParentKey: string | undefined;
		let lastTitle: string | undefined;
		let lastItemType: string | undefined;
		let firstError: string | undefined;
		const remaining: string[] = [];

		// 1. Desktop: try full Rust server-side metadata retrieval first.
		if (backend.mode === "desktop") {
			const metaRes = await backend
				.callApi("POST", "/api/add/retrieve-metadata", {
					attachmentKeys: keys,
					rename: true,
					autoTag: true,
				})
				.catch(() => null);
			if (
				metaRes &&
				metaRes.status >= 200 &&
				metaRes.status < 300 &&
				metaRes.data &&
				typeof metaRes.data === "object"
			) {
				const body = metaRes.data as {
					results?: Array<{ attachmentKey?: unknown; status?: unknown; itemKey?: unknown; error?: unknown }>;
					items?: unknown[];
				};
				const resList = Array.isArray(body.results) ? body.results : [];
				const itemsByKey = new Map<string, unknown>();
				for (const item of Array.isArray(body.items) ? body.items : []) {
					const k = extractCreatedKey(item);
					if (k) itemsByKey.set(k, item);
				}
				const handled = new Set<string>();
				for (const entry of resList) {
					const attKey = typeof entry.attachmentKey === "string" ? entry.attachmentKey.trim() : "";
					if (!attKey) continue;
					handled.add(attKey);
					const status = typeof entry.status === "string" ? entry.status : "";
					const parentKey = typeof entry.itemKey === "string" ? entry.itemKey.trim() : "";
					if ((status === "retrieved" || status === "existing") && parentKey) {
						found++;
						lastParentKey = parentKey;
						const extracted = extractItemFields(itemsByKey.get(parentKey));
						if (extracted.title) lastTitle = extracted.title;
						if (extracted.itemType) lastItemType = extracted.itemType;
					} else {
						remaining.push(attKey);
					}
				}
				for (const k of keys) {
					if (!handled.has(k)) remaining.push(k);
				}
			} else {
				remaining.push(...keys);
			}
		} else {
			remaining.push(...keys);
		}

		// 2. Native Host / Browser OPFS (and Desktop fallback): inspect PDF + CORS-safe Crossref/OpenAlex/OpenLibrary.
		for (const attKey of remaining) {
			try {
				const hints = await this.inspectPdfHintsBestEffort(backend, attKey);
				const enriched = await lookupMetadataForPdfHints(hints, "", this.fetchFn);
				if (!enriched) {
					failed++;
					firstError ??= "No DOI, arXiv ID, ISBN, or matching title found in this PDF.";
					continue;
				}
				const patch = this.buildMetadataPatch(enriched);
				const parentRes = await backend.callApi("POST", "/api/add/create-parent", {
					itemKey: attKey,
					itemType: enriched.itemType,
					title: enriched.title,
					data: patch,
				});
				let parentKey = "";
				if (
					parentRes.status >= 200 &&
					parentRes.status < 300 &&
					parentRes.data &&
					typeof parentRes.data === "object"
				) {
					const pr = parentRes.data as { parent?: unknown; parentKey?: unknown };
					parentKey =
						(typeof pr.parentKey === "string" && pr.parentKey.trim()) ||
						extractCreatedKey(pr.parent) ||
						extractCreatedKey(parentRes.data) ||
						"";
				}
				if (!parentKey) {
					failed++;
					firstError ??= extractErrorMessage(
						parentRes.data,
						`Could not create parent item (HTTP ${parentRes.status})`,
					);
					continue;
				}
				await this.patchItemWithFallback(settings, backend, parentKey, patch).catch(() => {});
				found++;
				lastParentKey = parentKey;
				lastTitle = enriched.title;
				lastItemType = enriched.itemType;
			} catch (err) {
				failed++;
				firstError ??= err instanceof Error ? err.message : String(err);
			}
		}

		return {
			ok: found > 0,
			mode: backend.mode,
			found,
			failed,
			...(lastParentKey ? { parentKey: lastParentKey } : {}),
			...(lastTitle ? { title: lastTitle } : {}),
			...(lastItemType ? { itemType: lastItemType } : {}),
			...(found === 0 && firstError ? { error: firstError } : {}),
		};
	}

	/**
	 * Add an item by DOI, arXiv ID, or ISBN — using Desktop `/api/add/identifier` when available,
	 * and falling back to CORS-safe browser lookup (Crossref / OpenAlex / Open Library) +
	 * `POST /api/items` on Native Host or Browser OPFS where backend outbound HTTP is disabled.
	 */
	async saveIdentifierWithBrowserFallback(
		settings: ExtensionSettings,
		identifier: string,
		options: SaveOptions = {},
	): Promise<SaveResult> {
		const primary = await this.saveIdentifier(settings, identifier, options);
		if (primary.ok || primary.mode === "offline" || primary.mode === "desktop") {
			return primary;
		}
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) return primary;
		const backend = resolved.backend;
		const enriched = await lookupMetadataByIdentifierString(identifier, this.fetchFn);
		if (!enriched) {
			return {
				ok: false,
				mode: backend.mode,
				error: `No bibliographic record found for "${identifier.trim()}".`,
			};
		}
		const collectionKey = (
			options.collectionKey !== undefined
				? options.collectionKey
				: (settings.defaultCollectionKey ?? "")
		).trim();
		const tags = normalizeTags(options.tags);
		const data = this.buildMetadataPatch(enriched);
		if (tags.length > 0) {
			data.tags = tags.map((tag) => ({ tag }));
		}
		const createRes = await backend.callApi("POST", "/api/items", {
			data,
			...(collectionKey ? { collections: [collectionKey] } : {}),
		});
		if (createRes.status < 200 || createRes.status >= 300) {
			return {
				ok: false,
				mode: backend.mode,
				error: extractErrorMessage(createRes.data, `Saving item failed (HTTP ${createRes.status})`),
			};
		}
		const key = extractCreatedKey(createRes.data) || "";
		if (key && collectionKey) {
			await backend
				.callApi("POST", `/api/collections/${encodeURIComponent(collectionKey)}/items`, {
					itemKeys: [key],
				})
				.catch(() => {});
		}
		return {
			ok: true,
			key,
			title: enriched.title,
			itemType: enriched.itemType,
			mode: backend.mode,
		};
	}

	/**
	 * Best-effort metadata upgrade when a PDF is manually attached to an existing sparse `webpage`
	 * item (for example, one saved before direct PDF metadata extraction).
	 */
	async enrichSparseParentFromPdf(
		settings: ExtensionSettings,
		parentKey: string,
		attachmentKey: string,
		pdfUrl: string,
		dataBase64?: string,
	): Promise<{ title: string; itemType: string } | null> {
		try {
			const resolved = await this.resolveBackend(settings);
			if (!resolved.backend) return null;
			const backend = resolved.backend;

			const hints = await this.inspectPdfHintsBestEffort(backend, attachmentKey, dataBase64);
			const enriched = await lookupMetadataForPdfHints(hints, pdfUrl, this.fetchFn);
			if (!enriched) return null;

			const patch = this.buildMetadataPatch(enriched);
			const res = await this.patchItemWithFallback(settings, backend, parentKey, patch);
			if (res.status >= 200 && res.status < 300) {
				return { title: enriched.title, itemType: enriched.itemType };
			}
			return null;
		} catch {
			return null;
		}
	}

	/**
	 * Retrieve bibliographic metadata from a child PDF attachment and update its existing parent
	 * item (e.g. an untitled `document` or bare `webpage`) in place.
	 */
	async retrieveMetadataForParentFromPdf(
		settings: ExtensionSettings,
		parentKey: string,
		attachmentKey: string,
	): Promise<RetrieveMetadataResult> {
		const pKey = parentKey.trim();
		const aKey = attachmentKey.trim();
		if (!pKey || !aKey) {
			return { ok: false, mode: "offline", found: 0, failed: 1, error: "Missing item or PDF key." };
		}
		const resolved = await this.resolveBackend(settings);
		if (!resolved.backend) {
			return {
				ok: false,
				mode: "offline",
				found: 0,
				failed: 1,
				error: resolved.error || "Zinc is unavailable. Open Zinc Desktop or enable the browser library.",
			};
		}
		const backend = resolved.backend;
		try {
			const hints = await this.inspectPdfHintsBestEffort(backend, aKey);
			const enriched = await lookupMetadataForPdfHints(hints, "", this.fetchFn);
			if (!enriched) {
				return {
					ok: false,
					mode: backend.mode,
					found: 0,
					failed: 1,
					error: "No DOI, arXiv ID, ISBN, or matching title found in this PDF.",
				};
			}
			const patch = this.buildMetadataPatch(enriched);
			const res = await this.patchItemWithFallback(settings, backend, pKey, patch);
			if (res.status < 200 || res.status >= 300) {
				return {
					ok: false,
					mode: backend.mode,
					found: 0,
					failed: 1,
					error: extractErrorMessage(res.data, `Updating item failed (HTTP ${res.status})`),
				};
			}
			return {
				ok: true,
				mode: backend.mode,
				found: 1,
				failed: 0,
				parentKey: pKey,
				title: enriched.title,
				itemType: enriched.itemType,
			};
		} catch (err) {
			return {
				ok: false,
				mode: backend.mode,
				found: 0,
				failed: 1,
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
				const result = await this.tryDesktop(settings);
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

	/**
	 * Pair this browser extension with Zinc Desktop once: first tries reading the per-user token
	 * from the registered native messaging host (zero-click), then falls back to `POST /api/auth/pair`
	 * which prompts for confirmation inside Zinc Desktop.
	 */
	async pairWithDesktop(
		settings: ExtensionSettings,
	): Promise<{ ok: true; token: string; source: "native" | "desktop" } | { ok: false; error: string }> {
		const fromNative = await this.tryAcquireTokenFromNative(settings.nativeHostName);
		if (fromNative) {
			return { ok: true, token: fromNative, source: "native" };
		}
		const baseUrl = `http://127.0.0.1:${settings.desktopPort}`;
		try {
			const res = await this.fetchFn(`${baseUrl}/api/auth/pair`, {
				method: "POST",
				headers: {
					Accept: "application/json",
					"Content-Type": "application/json",
				},
				body: JSON.stringify({ client: "Zinc Browser Extension" }),
			});
			const data = await parseFetchBody(res);
			if (
				res.status >= 200 &&
				res.status < 300 &&
				data &&
				typeof data === "object" &&
				typeof (data as { token?: unknown }).token === "string"
			) {
				const token = ((data as { token: string }).token).trim();
				if (token.length >= 32) {
					this.rememberDesktopToken(token);
					return { ok: true, token, source: "desktop" };
				}
			}
			return {
				ok: false,
				error: extractErrorMessage(data, `Pairing failed (HTTP ${res.status})`),
			};
		} catch (err) {
			return {
				ok: false,
				error: err instanceof Error ? err.message : String(err),
			};
		}
	}

	private resolveDesktopToken(settings: ExtensionSettings): string | undefined {
		const configured = settings.apiToken?.trim();
		if (configured) return configured;
		return this.acquiredDesktopToken ?? undefined;
	}

	private rememberDesktopToken(token: string): void {
		this.acquiredDesktopToken = token;
		if (this.onApiTokenFn) {
			void Promise.resolve(this.onApiTokenFn(token)).catch(() => { });
		}
	}

	private async tryAcquireTokenFromNative(nativeHostName: string): Promise<string | null> {
		try {
			const native = await this.tryNative(nativeHostName);
			if (!native.backend?.callMethod) return null;
			const res = await native.backend.callMethod("apiToken", "POST");
			if (
				res.status >= 200 &&
				res.status < 300 &&
				res.data &&
				typeof res.data === "object" &&
				typeof (res.data as { token?: unknown }).token === "string"
			) {
				const token = ((res.data as { token: string }).token).trim();
				if (token.length >= 32) {
					this.rememberDesktopToken(token);
					return token;
				}
			}
			return null;
		} catch {
			return null;
		}
	}

	private async tryDesktop(
		settings: ExtensionSettings,
	): Promise<{ backend?: ActiveBackend; error?: string }> {
		const port = settings.desktopPort;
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
			return { backend: this.makeDesktopBackend(baseUrl, settings, this.desktopProbeCache.version) };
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
		return { backend: this.makeDesktopBackend(baseUrl, settings, desktopVersion) };
	}

	private makeDesktopBackend(
		baseUrl: string,
		settings: ExtensionSettings,
		desktopVersion?: string,
	): ActiveBackend {
		const invalidateOnNetworkError = async <T>(fn: () => Promise<T>): Promise<T> => {
			try {
				return await fn();
			} catch (err) {
				this.desktopProbeCache = null;
				throw err;
			}
		};
		const authHeaders = (token?: string): Record<string, string> =>
			token ? { Authorization: `Bearer ${token}` } : {};
		return {
			mode: "desktop",
			desktopVersion,
			callApi: (method, path, body) =>
				invalidateOnNetworkError(async () => {
					const send = async (token?: string): Promise<HttpCallResult> => {
						const init: RequestInit = {
							method,
							headers: {
								Accept: "application/json",
								...authHeaders(token),
								...(body !== undefined ? { "Content-Type": "application/json" } : {}),
							},
							...(body !== undefined ? { body: JSON.stringify(body) } : {}),
						};
						const res = await this.fetchFn(`${baseUrl}${path}`, init);
						return {
							status: res.status,
							data: await parseFetchBody(res),
						};
					};
					const initialToken = this.resolveDesktopToken(settings);
					let result = await send(initialToken);
					if (result.status === 401) {
						const fresh = await this.tryAcquireTokenFromNative(settings.nativeHostName);
						if (fresh && fresh !== initialToken) {
							result = await send(fresh);
						}
					}
					return result;
				}),
			callBinary: (path) =>
				invalidateOnNetworkError(async () => {
					const send = async (token?: string) => {
						const res = await this.fetchFn(`${baseUrl}${path}`, {
							method: "GET",
							...(token ? { headers: authHeaders(token) } : {}),
						});
						return { status: res.status, body: new Uint8Array(await res.arrayBuffer()) };
					};
					const initialToken = this.resolveDesktopToken(settings);
					let result = await send(initialToken);
					if (result.status === 401) {
						const fresh = await this.tryAcquireTokenFromNative(settings.nativeHostName);
						if (fresh && fresh !== initialToken) {
							result = await send(fresh);
						}
					}
					return result;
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
