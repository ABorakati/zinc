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

function normalizeDoi(raw: string): string | undefined {
	const m = DOI_RE.exec(raw.trim());
	if (!m) return undefined;
	const cleaned = m[0].replace(/[/.,;)\]]+$/, "");
	return cleaned.length > 7 ? cleaned : undefined;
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

async function fetchArxivById(
	arxivId: string,
	fallbackUrl: string,
	fetchFn: typeof fetch,
): Promise<ResolvedPdfMetadata | null> {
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

/**
 * Resolve bibliographic metadata for a PDF using identifiers discovered in its URL and text
 * layer, falling back to a conservative Crossref title match. Returns `null` when no confident
 * external record is found.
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
			const hit = await fetchCrossrefByDoi(cand.id, pdfUrl, fetchFn);
			if (hit) return hit;
		} else if (cand.kind === "arxiv") {
			const hit = await fetchArxivById(cand.id, pdfUrl, fetchFn);
			if (hit) return hit;
		}
	}

	if (hints?.titleGuess) {
		const hit = await fetchCrossrefByTitle(hints.titleGuess, pdfUrl, fetchFn);
		if (hit) return hit;
	}

	return null;
}
