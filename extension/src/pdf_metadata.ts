// SPDX-License-Identifier: Apache-2.0

/**
 * Browser-side scholarly metadata lookup for direct PDFs (used in Browser-only OPFS mode
 * where the WASM DB worker has no outbound HTTP, and when upgrading sparse webpage items
 * after attaching a PDF).
 */

export interface PdfHintIdentifier {
	kind: string;
	id: string;
	raw?: string;
}

export interface PdfInspectHints {
	attachmentKey?: string;
	identifiers?: PdfHintIdentifier[];
	titleGuess?: string;
	textLen?: number;
}

export interface ResolvedPdfMetadata {
	itemType: string;
	title: string;
	creators?: Array<{ creatorType: string; firstName?: string; lastName?: string; name?: string }>;
	publicationTitle?: string;
	date?: string;
	volume?: string;
	issue?: string;
	pages?: string;
	DOI?: string;
	ISSN?: string;
	ISBN?: string;
	abstractNote?: string;
	publisher?: string;
	url?: string;
	extra?: string;
}

const DOI_RE = /10\.\d{4,9}\/[^\s"<>]+/;
const ARXIV_URL_RE = /arxiv\.org\/(?:abs|pdf)\/([^\s?#]+?)(?:\.pdf)?(?:$|[?#])/i;
const ARXIV_ID_RE = /\b(?:arXiv:\s*)?(\d{4}\.\d{4,5}(?:v\d+)?|[a-z-]+(?:\.[A-Z]{2})?\/\d{7}(?:v\d+)?)\b/i;
const ISBN_RE = /\b(?:ISBN(?:-1[03])?:?\s*)((?:97[89][-\s]?)?(?:\d[-\s]?){9}[\dXx])\b/i;

function normalizeDoi(raw: string): string | undefined {
	const m = DOI_RE.exec(raw.trim());
	if (!m) return undefined;
	const cleaned = m[0].replace(/[/.,;)\]]+$/, "");
	return cleaned.length > 7 ? cleaned : undefined;
}

function normalizeIsbn(raw: string): string | undefined {
	const digits = raw.replace(/[^0-9Xx]/g, "").toUpperCase();
	if (digits.length === 13 && (digits.startsWith("978") || digits.startsWith("979"))) {
		return digits;
	}
	if (digits.length === 10) {
		return digits;
	}
	return undefined;
}

/** Parse a single user-entered identifier string (DOI, arXiv ID, or ISBN). */
export function parseIdentifierInput(raw: string): PdfHintIdentifier | null {
	const trimmed = raw.trim();
	if (!trimmed) return null;
	const urlIds = extractUrlIdentifiers(trimmed);
	if (urlIds.length > 0) return urlIds[0]!;
	const doi = normalizeDoi(trimmed);
	if (doi) return { kind: "doi", id: doi, raw: trimmed };
	const arxivExplicit = /^arxiv:\s*(\S+)$/i.exec(trimmed)?.[1];
	if (arxivExplicit) {
		const id = arxivExplicit.replace(/v\d+$/i, "");
		return { kind: "arxiv", id, raw: trimmed };
	}
	if (/^\d{4}\.\d{4,5}(?:v\d+)?$/i.test(trimmed)) {
		return { kind: "arxiv", id: trimmed.replace(/v\d+$/i, ""), raw: trimmed };
	}
	const isbnMatch = ISBN_RE.exec(trimmed)?.[1] ?? (/^[0-9Xx\-\s]{10,20}$/.test(trimmed) ? trimmed : "");
	const isbn = isbnMatch ? normalizeIsbn(isbnMatch) : undefined;
	if (isbn) return { kind: "isbn", id: isbn, raw: trimmed };
	return null;
}

function decodePdfLiteral(raw: string): string {
	return raw
		.replace(/\\([()\\])/g, "$1")
		.replace(/\\n/g, " ")
		.replace(/\\r/g, " ")
		.replace(/\\t/g, " ")
		.replace(/\s+/g, " ")
		.trim();
}

/**
 * Pure-TS fallback hint extractor for raw PDF bytes when the backend's `/api/add/inspect-pdf`
 * route is unavailable (e.g. an older Native Host or Desktop binary). Reads uncompressed XMP
 * packets, PDF `/Info` fields, and raw ASCII DOI/arXiv/ISBN tokens.
 */
export function extractHintsFromPdfBytes(bytes: Uint8Array): PdfInspectHints {
	if (!bytes || bytes.byteLength === 0) {
		return { identifiers: [], titleGuess: "", textLen: 0 };
	}
	// Inspect up to the first 512 KiB + last 128 KiB (PDF /Info & XMP often live near start or end).
	const headLimit = Math.min(bytes.byteLength, 512 * 1024);
	const decoder = new TextDecoder("latin1");
	let sample = decoder.decode(bytes.subarray(0, headLimit));
	if (bytes.byteLength > headLimit) {
		const tailStart = Math.max(headLimit, bytes.byteLength - 128 * 1024);
		sample += "\n" + decoder.decode(bytes.subarray(tailStart));
	}

	const identifiers: PdfHintIdentifier[] = [];
	const seen = new Set<string>();
	const addId = (kind: string, id: string): void => {
		const k = `${kind}:${id.toLowerCase()}`;
		if (seen.has(k)) return;
		seen.add(k);
		identifiers.push({ kind, id, raw: id });
	};

	// 1. XMP DOI tags (<prism:doi>, <pdf:DOI>, <dc:identifier>doi:...)
	const xmpDoiPatterns = [
		/<(?:prism:doi|pdf:DOI|pdfx:doi)\b[^>]*>([^<]+)<\/(?:prism:doi|pdf:DOI|pdfx:doi)>/gi,
		/(?:prism:doi|pdf:DOI)="([^"]+)"/gi,
		/<dc:identifier\b[^>]*>([^<]+)<\/dc:identifier>/gi,
	];
	for (const re of xmpDoiPatterns) {
		let m: RegExpExecArray | null;
		while ((m = re.exec(sample)) !== null) {
			const d = normalizeDoi(m[1] ?? "");
			if (d) addId("doi", d);
		}
	}

	// 2. General DOI tokens in uncompressed PDF text / URI annotations (/URI (https://doi.org/...))
	const doiGlobal = /\b10\.\d{4,9}\/[A-Za-z0-9._;()/:+\-]{3,120}/g;
	let dm: RegExpExecArray | null;
	while ((dm = doiGlobal.exec(sample)) !== null && identifiers.length < 6) {
		const d = normalizeDoi(dm[0] ?? "");
		if (d && !/^10\.0+\//.test(d)) addId("doi", d);
	}

	// 3. arXiv IDs in XMP / text / links
	const arxivGlobal = /\barXiv:\s*(\d{4}\.\d{4,5}(?:v\d+)?|[a-z-]+\/\d{7}(?:v\d+)?)/gi;
	let am: RegExpExecArray | null;
	while ((am = arxivGlobal.exec(sample)) !== null && identifiers.length < 8) {
		const id = (am[1] ?? "").replace(/v\d+$/i, "");
		if (id) addId("arxiv", id);
	}

	// 4. Title from XMP <dc:title>...<rdf:li>...</rdf:li> or PDF /Title (...)
	let titleGuess = "";
	const xmpTitleBlock = /<dc:title\b[^>]*>([\s\S]*?)<\/dc:title>/i.exec(sample)?.[1];
	if (xmpTitleBlock) {
		const li = /<rdf:li\b[^>]*>([^<]+)<\/rdf:li>/i.exec(xmpTitleBlock)?.[1] ?? xmpTitleBlock;
		const cleaned = decodeXmlEntities(stripTags(li));
		if (cleaned.length >= 6 && cleaned.length <= 300) {
			titleGuess = cleaned;
		}
	}
	if (!titleGuess) {
		const infoTitle = /\/Title\s*\(([^()\\]*(?:\\.[^()\\]*)*)\)/.exec(sample)?.[1];
		if (infoTitle) {
			const cleaned = decodePdfLiteral(infoTitle);
			// Ignore UTF-16 BOM raw strings or generic software titles
			if (
				cleaned.length >= 6 &&
				cleaned.length <= 300 &&
				!cleaned.startsWith("\xfe\xff") &&
				!/^(microsoft word|untitled|document\d*|slide\s*\d*)$/i.test(cleaned)
			) {
				titleGuess = cleaned;
			}
		}
	}

	return {
		identifiers,
		titleGuess,
		textLen: sample.length,
	};
}

/** Extract DOI / arXiv ID embedded directly in a PDF URL (e.g. arxiv.org/pdf/2301.12345). */
export function extractUrlIdentifiers(url: string): PdfHintIdentifier[] {
	const out: PdfHintIdentifier[] = [];
	if (!url) return out;
	let decoded = url;
	try {
		decoded = decodeURIComponent(url);
	} catch {
		// keep raw URL
	}
	const arxiv = ARXIV_URL_RE.exec(decoded)?.[1]?.replace(/\/+$/, "");
	if (arxiv) {
		out.push({ kind: "arxiv", id: arxiv, raw: arxiv });
	}
	const doiPath = /\/doi\/(?:(?:full|abs|pdf|epdf|pdfdirect)\/)?(10\.\d{4,9}\/[^\s?#]+)/i.exec(
		decoded,
	);
	const doi = normalizeDoi(doiPath?.[1] ?? "");
	if (doi) {
		out.push({ kind: "doi", id: doi, raw: doi });
	}
	return out;
}

/** Clean human-readable fallback title derived from a PDF filename or URL. */
export function cleanPdfTitleFromUrl(url: string, filename?: string): string {
	let raw = (filename ?? "").trim();
	if (!raw && url) {
		try {
			raw = decodeURIComponent(new URL(url).pathname.split("/").filter(Boolean).pop() ?? "");
		} catch {
			raw = "";
		}
	}
	const stripped = raw
		.replace(/\.pdf$/i, "")
		.replace(/[_+]+/g, " ")
		.replace(/\s+/g, " ")
		.trim();
	if (stripped && stripped.toLowerCase() !== "document") {
		return stripped;
	}
	return "PDF Document";
}

function stripTags(html: string): string {
	return html
		.replace(/<[^>]+>/g, " ")
		.replace(/\s+/g, " ")
		.trim();
}

function formatDateParts(parts: unknown): string | undefined {
	if (!Array.isArray(parts) || !Array.isArray(parts[0])) return undefined;
	const row = parts[0].filter((n): n is number => typeof n === "number" && Number.isFinite(n));
	if (row.length === 0) return undefined;
	const y = String(row[0]);
	if (row.length === 1) return y;
	const m = String(row[1]).padStart(2, "0");
	if (row.length === 2) return `${y}-${m}`;
	const d = String(row[2]).padStart(2, "0");
	return `${y}-${m}-${d}`;
}

function crossrefTypeToZinc(raw: unknown): string {
	switch (String(raw ?? "").toLowerCase()) {
		case "journal-article":
			return "journalArticle";
		case "posted-content":
			return "preprint";
		case "proceedings-article":
			return "conferencePaper";
		case "book":
		case "monograph":
		case "edited-book":
			return "book";
		case "book-chapter":
			return "bookSection";
		case "dissertation":
			return "thesis";
		case "report":
			return "report";
		default:
			return "journalArticle";
	}
}

function mapCrossrefMessage(msg: Record<string, unknown>, fallbackUrl: string): ResolvedPdfMetadata | null {
	const titleArr = Array.isArray(msg.title) ? msg.title : [];
	const rawTitle = typeof titleArr[0] === "string" ? stripTags(titleArr[0]) : "";
	if (!rawTitle) return null;

	const creators: NonNullable<ResolvedPdfMetadata["creators"]> = [];
	if (Array.isArray(msg.author)) {
		for (const a of msg.author) {
			if (!a || typeof a !== "object") continue;
			const obj = a as { given?: unknown; family?: unknown; name?: unknown };
			const family = typeof obj.family === "string" ? obj.family.trim() : "";
			const given = typeof obj.given === "string" ? obj.given.trim() : "";
			const name = typeof obj.name === "string" ? obj.name.trim() : "";
			if (family) {
				creators.push({ creatorType: "author", firstName: given, lastName: family });
			} else if (name) {
				creators.push({ creatorType: "author", name });
			}
		}
	}

	const containerArr = Array.isArray(msg["container-title"]) ? msg["container-title"] : [];
	const publicationTitle =
		typeof containerArr[0] === "string" ? stripTags(containerArr[0]) : undefined;
	const date =
		formatDateParts((msg["published-print"] as { "date-parts"?: unknown } | undefined)?.["date-parts"]) ||
		formatDateParts((msg["published-online"] as { "date-parts"?: unknown } | undefined)?.["date-parts"]) ||
		formatDateParts((msg.issued as { "date-parts"?: unknown } | undefined)?.["date-parts"]) ||
		formatDateParts((msg.created as { "date-parts"?: unknown } | undefined)?.["date-parts"]);
	const doi = typeof msg.DOI === "string" && msg.DOI.trim() ? msg.DOI.trim() : undefined;
	const volume = typeof msg.volume === "string" && msg.volume.trim() ? msg.volume.trim() : undefined;
	const issue = typeof msg.issue === "string" && msg.issue.trim() ? msg.issue.trim() : undefined;
	const pages = typeof msg.page === "string" && msg.page.trim() ? msg.page.trim() : undefined;
	const issnArr = Array.isArray(msg.ISSN) ? msg.ISSN : [];
	const issn = typeof issnArr[0] === "string" ? issnArr[0].trim() : undefined;
	const publisher =
		typeof msg.publisher === "string" && msg.publisher.trim() ? msg.publisher.trim() : undefined;
	const abstractNote =
		typeof msg.abstract === "string" && msg.abstract.trim() ? stripTags(msg.abstract) : undefined;
	const itemUrl =
		typeof msg.URL === "string" && /^https?:/i.test(msg.URL) ? msg.URL : fallbackUrl;

	return {
		itemType: crossrefTypeToZinc(msg.type),
		title: rawTitle,
		...(creators.length > 0 ? { creators } : {}),
		...(publicationTitle ? { publicationTitle } : {}),
		...(date ? { date } : {}),
		...(volume ? { volume } : {}),
		...(issue ? { issue } : {}),
		...(pages ? { pages } : {}),
		...(doi ? { DOI: doi } : {}),
		...(issn ? { ISSN: issn } : {}),
		...(publisher ? { publisher } : {}),
		...(abstractNote ? { abstractNote } : {}),
		...(itemUrl ? { url: itemUrl } : {}),
	};
}

function normalizeWords(text: string): string[] {
	return text
		.toLowerCase()
		.replace(/[^a-z0-9]+/g, " ")
		.trim()
		.split(/\s+/)
		.filter((w) => w.length >= 2);
}

function titleOverlapScore(guess: string, candidate: string): number {
	const a = new Set(normalizeWords(guess));
	const b = new Set(normalizeWords(candidate));
	if (a.size === 0 || b.size === 0) return 0;
	let common = 0;
	for (const w of a) {
		if (b.has(w)) common++;
	}
	return common / Math.max(a.size, b.size);
}

async function fetchCrossrefByDoi(
	doi: string,
	fallbackUrl: string,
	fetchFn: typeof fetch,
): Promise<ResolvedPdfMetadata | null> {
	try {
		const res = await fetchFn(
			`https://api.crossref.org/works/${encodeURIComponent(doi)}`,
			{ headers: { Accept: "application/json" } },
		);
		if (!res.ok) return null;
		const data = (await res.json()) as { message?: Record<string, unknown> };
		return data?.message ? mapCrossrefMessage(data.message, fallbackUrl) : null;
	} catch {
		return null;
	}
}

async function fetchCrossrefByTitle(
	guess: string,
	fallbackUrl: string,
	fetchFn: typeof fetch,
): Promise<ResolvedPdfMetadata | null> {
	const trimmed = guess.trim();
	if (trimmed.length < 12) return null;
	try {
		const res = await fetchFn(
			`https://api.crossref.org/works?query.bibliographic=${encodeURIComponent(trimmed)}&rows=3`,
			{ headers: { Accept: "application/json" } },
		);
		if (!res.ok) return null;
		const data = (await res.json()) as {
			message?: { items?: Array<Record<string, unknown>> };
		};
		const items = data?.message?.items ?? [];
		for (const raw of items) {
			const mapped = mapCrossrefMessage(raw, fallbackUrl);
			if (!mapped) continue;
			if (titleOverlapScore(trimmed, mapped.title) >= 0.72) {
				return mapped;
			}
		}
		return null;
	} catch {
		return null;
	}
}

function decodeXmlEntities(s: string): string {
	return s
		.replace(/&amp;/g, "&")
		.replace(/&lt;/g, "<")
		.replace(/&gt;/g, ">")
		.replace(/&quot;/g, '"')
		.replace(/&#39;/g, "'")
		.replace(/\s+/g, " ")
		.trim();
}

function splitName(full: string): { creatorType: string; firstName?: string; lastName?: string; name?: string } {
	const cleaned = full.trim();
	const parts = cleaned.split(/\s+/);
	if (parts.length <= 1) {
		return { creatorType: "author", name: cleaned };
	}
	return {
		creatorType: "author",
		firstName: parts.slice(0, -1).join(" "),
		lastName: parts[parts.length - 1]!,
	};
}

function mapOpenAlexWork(work: Record<string, unknown>, fallbackUrl: string): ResolvedPdfMetadata | null {
	const rawTitle =
		typeof work.display_name === "string"
			? stripTags(work.display_name)
			: typeof work.title === "string"
				? stripTags(work.title)
				: "";
	if (!rawTitle) return null;

	const creators: NonNullable<ResolvedPdfMetadata["creators"]> = [];
	if (Array.isArray(work.authorships)) {
		for (const auth of work.authorships) {
			if (!auth || typeof auth !== "object") continue;
			const author = (auth as { author?: { display_name?: unknown } }).author;
			const name = typeof author?.display_name === "string" ? author.display_name.trim() : "";
			if (name) creators.push(splitName(name));
		}
	}

	const rawType = String(work.type ?? "").toLowerCase();
	let itemType = "journalArticle";
	if (rawType === "preprint") itemType = "preprint";
	else if (rawType === "book" || rawType === "monograph") itemType = "book";
	else if (rawType === "book-chapter") itemType = "bookSection";
	else if (rawType === "proceedings-article") itemType = "conferencePaper";
	else if (rawType === "dissertation") itemType = "thesis";
	else if (rawType === "report") itemType = "report";

	const primaryLoc = (work.primary_location ?? null) as
		| { source?: { display_name?: unknown; issn_l?: unknown }; landing_page_url?: unknown }
		| null;
	const publicationTitle =
		typeof primaryLoc?.source?.display_name === "string" && primaryLoc.source.display_name.trim()
			? primaryLoc.source.display_name.trim()
			: undefined;
	const issn =
		typeof primaryLoc?.source?.issn_l === "string" && primaryLoc.source.issn_l.trim()
			? primaryLoc.source.issn_l.trim()
			: undefined;

	const biblio = (work.biblio ?? null) as
		| { volume?: unknown; issue?: unknown; first_page?: unknown; last_page?: unknown }
		| null;
	const volume = typeof biblio?.volume === "string" && biblio.volume.trim() ? biblio.volume.trim() : undefined;
	const issue = typeof biblio?.issue === "string" && biblio.issue.trim() ? biblio.issue.trim() : undefined;
	const firstPage = typeof biblio?.first_page === "string" ? biblio.first_page.trim() : "";
	const lastPage = typeof biblio?.last_page === "string" ? biblio.last_page.trim() : "";
	const pages = firstPage ? (lastPage && lastPage !== firstPage ? `${firstPage}-${lastPage}` : firstPage) : undefined;

	const date =
		(typeof work.publication_date === "string" && work.publication_date.trim()) ||
		(typeof work.publication_year === "number" ? String(work.publication_year) : undefined);

	const rawDoi = typeof work.doi === "string" ? normalizeDoi(work.doi) : undefined;
	const landingUrl =
		typeof primaryLoc?.landing_page_url === "string" && /^https?:/i.test(primaryLoc.landing_page_url)
			? primaryLoc.landing_page_url
			: fallbackUrl;

	return {
		itemType,
		title: rawTitle,
		...(creators.length > 0 ? { creators } : {}),
		...(publicationTitle ? { publicationTitle } : {}),
		...(date ? { date } : {}),
		...(volume ? { volume } : {}),
		...(issue ? { issue } : {}),
		...(pages ? { pages } : {}),
		...(rawDoi ? { DOI: rawDoi } : {}),
		...(issn ? { ISSN: issn } : {}),
		...(landingUrl ? { url: landingUrl } : {}),
	};
}

async function fetchOpenAlexByDoi(
	doi: string,
	fallbackUrl: string,
	fetchFn: typeof fetch,
): Promise<ResolvedPdfMetadata | null> {
	try {
		const res = await fetchFn(
			`https://api.openalex.org/works/https://doi.org/${encodeURIComponent(doi)}`,
			{ headers: { Accept: "application/json" } },
		);
		if (!res.ok) return null;
		const work = (await res.json()) as Record<string, unknown>;
		return work && typeof work === "object" ? mapOpenAlexWork(work, fallbackUrl) : null;
	} catch {
		return null;
	}
}

async function fetchOpenAlexByTitle(
	guess: string,
	fallbackUrl: string,
	fetchFn: typeof fetch,
): Promise<ResolvedPdfMetadata | null> {
	const trimmed = guess.trim();
	if (trimmed.length < 12) return null;
	try {
		const res = await fetchFn(
			`https://api.openalex.org/works?search=${encodeURIComponent(trimmed)}&per-page=3`,
			{ headers: { Accept: "application/json" } },
		);
		if (!res.ok) return null;
		const data = (await res.json()) as { results?: Array<Record<string, unknown>> };
		for (const work of data?.results ?? []) {
			const mapped = mapOpenAlexWork(work, fallbackUrl);
			if (!mapped) continue;
			if (titleOverlapScore(trimmed, mapped.title) >= 0.72) {
				return mapped;
			}
		}
		return null;
	} catch {
		return null;
	}
}

async function fetchOpenLibraryByIsbn(
	isbn: string,
	fallbackUrl: string,
	fetchFn: typeof fetch,
): Promise<ResolvedPdfMetadata | null> {
	try {
		const res = await fetchFn(
			`https://openlibrary.org/isbn/${encodeURIComponent(isbn)}.json`,
			{ headers: { Accept: "application/json" } },
		);
		if (!res.ok) return null;
		const data = (await res.json()) as Record<string, unknown>;
		const title = typeof data.title === "string" ? data.title.trim() : "";
		if (!title) return null;
		const publisher = Array.isArray(data.publishers) && typeof data.publishers[0] === "string"
			? data.publishers[0].trim()
			: undefined;
		const date = typeof data.publish_date === "string" ? data.publish_date.trim() : undefined;
		return {
			itemType: "book",
			title,
			ISBN: isbn,
			...(publisher ? { publisher } : {}),
			...(date ? { date } : {}),
			...(fallbackUrl ? { url: fallbackUrl } : {}),
		};
	} catch {
		return null;
	}
}

async function fetchArxivById(
	arxivId: string,
	fallbackUrl: string,
	fetchFn: typeof fetch,
): Promise<ResolvedPdfMetadata | null> {
	const bareId = arxivId.replace(/v\d+$/i, "");
	// Try OpenAlex via arXiv's canonical DOI (10.48550/arXiv.<id>) first: OpenAlex sends
	// `Access-Control-Allow-Origin: *`, whereas export.arxiv.org lacks CORS headers in MV3.
	const openAlexHit = await fetchOpenAlexByDoi(
		`10.48550/arXiv.${bareId}`,
		`https://arxiv.org/abs/${arxivId}` || fallbackUrl,
		fetchFn,
	);
	if (openAlexHit) {
		return {
			...openAlexHit,
			itemType: openAlexHit.itemType || "preprint",
			extra: openAlexHit.extra || `arXiv: ${arxivId}`,
		};
	}

	try {
		const res = await fetchFn(
			`https://export.arxiv.org/api/query?id_list=${encodeURIComponent(arxivId)}`,
			{ headers: { Accept: "application/atom+xml, application/xml, text/xml" } },
		);
		if (!res.ok) return null;
		const xml = await res.text();
		const entry = /<entry\b[^>]*>([\s\S]*?)<\/entry>/i.exec(xml)?.[1];
		if (!entry) return null;
		const titleRaw = /<title\b[^>]*>([\s\S]*?)<\/title>/i.exec(entry)?.[1];
		const title = titleRaw ? decodeXmlEntities(titleRaw) : "";
		if (!title) return null;

		const authors: NonNullable<ResolvedPdfMetadata["creators"]> = [];
		const authorRe = /<author\b[^>]*>[\s\S]*?<name\b[^>]*>([\s\S]*?)<\/name>[\s\S]*?<\/author>/gi;
		let m: RegExpExecArray | null;
		while ((m = authorRe.exec(entry)) !== null) {
			const name = decodeXmlEntities(m[1] ?? "");
			if (name) authors.push(splitName(name));
		}
		const summaryRaw = /<summary\b[^>]*>([\s\S]*?)<\/summary>/i.exec(entry)?.[1];
		const abstractNote = summaryRaw ? decodeXmlEntities(summaryRaw) : undefined;
		const publishedRaw = /<published\b[^>]*>([\s\S]*?)<\/published>/i.exec(entry)?.[1];
		const date = publishedRaw ? publishedRaw.trim().slice(0, 10) : undefined;
		const doiRaw = /<arxiv:doi\b[^>]*>([\s\S]*?)<\/arxiv:doi>/i.exec(entry)?.[1];
		const doi = doiRaw ? normalizeDoi(decodeXmlEntities(doiRaw)) : undefined;

		return {
			itemType: "preprint",
			title,
			...(authors.length > 0 ? { creators: authors } : {}),
			...(date ? { date } : {}),
			...(doi ? { DOI: doi } : {}),
			...(abstractNote ? { abstractNote } : {}),
			url: `https://arxiv.org/abs/${arxivId}` || fallbackUrl,
			extra: `arXiv: ${arxivId}`,
		};
	} catch {
		return null;
	}
}

/** Resolve a single DOI, arXiv ID, or ISBN string over CORS-friendly bibliographic APIs. */
export async function lookupMetadataByIdentifierString(
	raw: string,
	fetchFn: typeof fetch = globalThis.fetch,
): Promise<ResolvedPdfMetadata | null> {
	const parsed = parseIdentifierInput(raw);
	if (!parsed) return null;
	return lookupMetadataForPdfHints({ identifiers: [parsed] }, "", fetchFn);
}

/**
 * Resolve bibliographic metadata for a PDF using identifiers discovered in its URL and text
 * layer, falling back to a conservative Crossref / OpenAlex title match. Returns `null` when
 * no confident external record is found.
 */
export async function lookupMetadataForPdfHints(
	hints: PdfInspectHints | null | undefined,
	pdfUrl: string,
	fetchFn: typeof fetch = globalThis.fetch,
): Promise<ResolvedPdfMetadata | null> {
	const seen = new Set<string>();
	const candidates: PdfHintIdentifier[] = [];
	const push = (entry: PdfHintIdentifier): void => {
		const kind = entry.kind.toLowerCase();
		const id = entry.id.trim();
		if (!id) return;
		const key = `${kind}:${id.toLowerCase()}`;
		if (seen.has(key)) return;
		seen.add(key);
		candidates.push({ kind, id, ...(entry.raw ? { raw: entry.raw } : {}) });
	};

	for (const id of extractUrlIdentifiers(pdfUrl)) push(id);
	for (const id of hints?.identifiers ?? []) push(id);

	for (const cand of candidates) {
		if (cand.kind === "doi") {
			const hit =
				(await fetchCrossrefByDoi(cand.id, pdfUrl, fetchFn)) ||
				(await fetchOpenAlexByDoi(cand.id, pdfUrl, fetchFn));
			if (hit) return hit;
		} else if (cand.kind === "arxiv") {
			const hit = await fetchArxivById(cand.id, pdfUrl, fetchFn);
			if (hit) return hit;
		} else if (cand.kind === "isbn") {
			const hit = await fetchOpenLibraryByIsbn(cand.id, pdfUrl, fetchFn);
			if (hit) return hit;
		}
	}

	if (hints?.titleGuess) {
		const hit =
			(await fetchCrossrefByTitle(hints.titleGuess, pdfUrl, fetchFn)) ||
			(await fetchOpenAlexByTitle(hints.titleGuess, pdfUrl, fetchFn));
		if (hit) return hit;
	}

	return null;
}
