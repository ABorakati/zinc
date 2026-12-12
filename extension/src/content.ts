// SPDX-License-Identifier: Apache-2.0

import { extractSearchResults } from "./multi_extract.ts";
import type {
	CapturedPage,
	FetchPdfBytesResponse,
	ToastMessage,
	ToastStatus,
} from "./types.ts";

/** Maximum serialized HTML size sent to Zinc (2 MiB UTF-8). */
export const MAX_HTML_BYTES = 2 * 1024 * 1024;
/** Maximum PDF size the content script fetches for attaching (50 MiB). */
export const MAX_PDF_BYTES = 50 * 1024 * 1024;
const MAX_HEAD_BYTES = 512 * 1024;
const TOAST_HOST_ID = "zinc-connector-toast-host";
const CONTENT_FLAG = "__ZINC_CONTENT_SCRIPT_INSTALLED__";

const utf8Encoder = new TextEncoder();

function byteLength(text: string): number {
	return utf8Encoder.encode(text).byteLength;
}

/** Truncate a JS string to at most `maxBytes` UTF-8 bytes without splitting UTF-16 surrogates. */
function truncateUtf8(text: string, maxBytes: number): string {
	if (maxBytes <= 0 || text.length === 0) return "";
	if (byteLength(text) <= maxBytes) return text;

	// Binary search by UTF-16 code unit index, keeping surrogate pairs intact.
	let lo = 0;
	let hi = text.length;
	while (lo < hi) {
		const mid = (lo + hi + 1) >>> 1;
		const candidate = text.slice(0, mid);
		if (byteLength(candidate) <= maxBytes) {
			lo = mid;
		} else {
			hi = mid - 1;
		}
	}

	// Avoid ending on a dangling high surrogate (0xD800..0xDBFF).
	if (lo > 0) {
		const lastCode = text.charCodeAt(lo - 1);
		if (lastCode >= 0xd800 && lastCode <= 0xdbff) {
			lo--;
		}
	}
	return text.slice(0, lo);
}

function resolveHttpUrl(raw: string | null | undefined, baseUrl: string): string | undefined {
	if (!raw) return undefined;
	const trimmed = raw.trim();
	if (!trimmed) return undefined;
	try {
		const resolved = new URL(trimmed, baseUrl);
		if (resolved.protocol === "http:" || resolved.protocol === "https:") {
			return resolved.href;
		}
	} catch {
		// ignore invalid URLs
	}
	return undefined;
}

function stripHash(href: string): string {
	const i = href.indexOf("#");
	return i === -1 ? href : href.slice(0, i);
}

/** True when an anchor target looks like a publisher PDF download link. */
function looksLikePdfLink(target: URL): boolean {
	const path = target.pathname.toLowerCase();
	if (/\.pdf$/.test(path)) return true;
	if (
		path.includes("/pdf/") ||
		path.endsWith("/pdf") ||
		path.includes("/pdfdirect/") ||
		path.includes("/pdfs/") ||
		path.includes("/action/showpdf")
	) {
		return true;
	}
	return (
		target.searchParams.get("download")?.toLowerCase() === "pdf" ||
		target.searchParams.get("type")?.toLowerCase() === "pdf"
	);
}

const PDF_ANCHOR_CUE_SELECTOR = [
	'a[href][data-track-action*="pdf" i]',
	'a[href][data-test*="pdf" i]',
	'a[href][aria-label*="download pdf" i]',
	'a[href][title*="pdf" i]',
].join(", ");

/** Zotero-style PDF URL derived from well-known preprint server URL layouts. */
function preprintPdfUrl(url: string): string | undefined {
	let parsed: URL;
	try {
		parsed = new URL(url);
	} catch {
		return undefined;
	}
	const host = parsed.hostname.toLowerCase();
	const isHost = (domain: string) => host === domain || host.endsWith(`.${domain}`);

	if (isHost("arxiv.org")) {
		const id = /^\/abs\/(.+?)\/*$/i.exec(parsed.pathname)?.[1];
		if (id) return `https://arxiv.org/pdf/${id}.pdf`;
		return undefined;
	}
	if (isHost("biorxiv.org") || isHost("medrxiv.org")) {
		const rest = /^\/content\/(.+)$/i.exec(parsed.pathname)?.[1];
		if (!rest) return undefined;
		const bare = rest
			.replace(/\/+$/, "")
			.replace(/\.(?:full|abstract)(?:-text)?$/i, "")
			.replace(/\/+$/, "");
		if (!bare || /\.pdf$/i.test(bare)) return undefined;
		return `https://${parsed.hostname}/content/${bare}.full.pdf`;
	}
	return undefined;
}

export function detectPdf(doc: Document, url: string): { isPdf: boolean; pdfUrl?: string } {
	const embed = doc.querySelector<HTMLEmbedElement>('embed[type="application/pdf"]');
	const looksLikePdfUrl = (() => {
		try {
			return /\.pdf$/i.test(new URL(url).pathname);
		} catch {
			return /\.pdf(\?|#|$)/i.test(url);
		}
	})();

	const isPdf =
		doc.contentType === "application/pdf" || embed !== null || looksLikePdfUrl;

	if (isPdf) {
		const embedSrc = embed?.getAttribute("src");
		const resolvedEmbed =
			embedSrc && embedSrc !== "about:blank" ? resolveHttpUrl(embedSrc, url) : undefined;
		return { isPdf: true, pdfUrl: resolvedEmbed || url };
	}

	const metaPdfSelectors = [
		'meta[name="citation_pdf_url" i]',
		'meta[name="eprints.document_url" i]',
		'meta[name="wkhealth_pdf_url" i]',
		'meta[name="bepress_citation_pdf_url" i]',
	];
	for (const selector of metaPdfSelectors) {
		const el = doc.querySelector<HTMLMetaElement>(selector);
		const candidate = resolveHttpUrl(el?.getAttribute("content"), url);
		if (candidate) return { isPdf: false, pdfUrl: candidate };
	}

	const altPdfLink = doc.querySelector<HTMLLinkElement>(
		'link[rel="alternate" i][type="application/pdf" i]',
	);
	const resolvedAlt = resolveHttpUrl(altPdfLink?.getAttribute("href"), url);
	if (resolvedAlt) return { isPdf: false, pdfUrl: resolvedAlt };

	const preprint = preprintPdfUrl(url);
	if (preprint) return { isPdf: false, pdfUrl: preprint };

	// Publisher PDF anchors: URL-shape matches first, then semantic attribute cues.
	const anchors = doc.querySelectorAll<HTMLAnchorElement>("a[href]");
	for (let i = 0; i < anchors.length && i < 250; i++) {
		const resolved = resolveHttpUrl(anchors[i]!.getAttribute("href"), url);
		if (!resolved) continue;
		try {
			if (looksLikePdfLink(new URL(resolved))) return { isPdf: false, pdfUrl: resolved };
		} catch {
			// skip
		}
	}

	const pageNoHash = stripHash(url);
	const cueAnchors = doc.querySelectorAll<HTMLAnchorElement>(PDF_ANCHOR_CUE_SELECTOR);
	for (let i = 0; i < cueAnchors.length && i < 50; i++) {
		const resolved = resolveHttpUrl(cueAnchors[i]!.getAttribute("href"), url);
		// Skip self-links such as `href="#"`: they point at the HTML page, not a PDF.
		if (resolved && stripHash(resolved) !== pageNoHash) {
			return { isPdf: false, pdfUrl: resolved };
		}
	}

	return { isPdf: false };
}

function filenameFromContentDisposition(header: string | null): string | undefined {
	if (!header) return undefined;
	const star = /filename\*\s*=\s*([^']*)'[^']*'([^;]+)/i.exec(header);
	if (star?.[2]) {
		try {
			return decodeURIComponent(star[2].trim().replace(/^"|"$/g, ""));
		} catch {
			// fall through to the plain filename
		}
	}
	const plain = /filename\s*=\s*(?:"([^"]*)"|([^;]+))/i.exec(header);
	const value = (plain?.[1] ?? plain?.[2])?.trim();
	return value || undefined;
}

function sanitizePdfFilename(raw: string | undefined): string {
	let name = (raw ?? "")
		// eslint-disable-next-line no-control-regex
		.replace(/[\u0000-\u001f\u007f]/g, "")
		.split(/[\\/]/)
		.pop()!
		.trim();
	if (!name || name === "." || name === "..") return "document.pdf";
	if (!/\.pdf$/i.test(name)) name += ".pdf";
	return name;
}

function derivePdfFilename(response: Response, pdfUrl: string): string {
	const fromHeader = filenameFromContentDisposition(response.headers.get("content-disposition"));
	if (fromHeader) return sanitizePdfFilename(fromHeader);
	try {
		const last = new URL(pdfUrl).pathname.split("/").filter(Boolean).pop();
		if (last) {
			let decoded = last;
			try {
				decoded = decodeURIComponent(last);
			} catch {
				// keep the raw segment
			}
			return sanitizePdfFilename(decoded);
		}
	} catch {
		// fall through
	}
	return "document.pdf";
}

/** Base64-encode in chunks (a multiple of 3 bytes) so large PDFs never overflow the call stack. */
function bytesToBase64(bytes: Uint8Array): string {
	const CHUNK = 3 * 8192;
	let out = "";
	for (let i = 0; i < bytes.length; i += CHUNK) {
		out += btoa(String.fromCharCode.apply(null, bytes.subarray(i, i + CHUNK) as unknown as number[]));
	}
	return out;
}

const PDF_MAGIC = [0x25, 0x50, 0x44, 0x46, 0x2d]; // "%PDF-"

function hasPdfMagic(bytes: Uint8Array): boolean {
	return PDF_MAGIC.every((b, i) => bytes[i] === b);
}

/**
 * Download a PDF with the page's own cookies, SSO session, User-Agent, and Referer, so
 * paywalled files that Zinc Desktop cannot fetch directly still reach the library.
 */
export async function fetchPdfBytesInPage(pdfUrl: string): Promise<FetchPdfBytesResponse> {
	let target: URL;
	try {
		target = new URL(pdfUrl);
	} catch {
		return { ok: false, error: "Invalid PDF URL" };
	}
	if (target.protocol !== "http:" && target.protocol !== "https:") {
		return { ok: false, error: "PDF URL must use http or https" };
	}

	try {
		const response = await fetch(target.href, {
			credentials: "include",
			headers: { Accept: "application/pdf, */*;q=0.5" },
		});
		if (!response.ok) {
			return { ok: false, error: `PDF download failed (HTTP ${response.status})` };
		}
		const tooLarge = `PDF is larger than ${MAX_PDF_BYTES / (1024 * 1024)} MiB`;
		const declared = Number(response.headers.get("content-length"));
		if (Number.isFinite(declared) && declared > MAX_PDF_BYTES) {
			void response.body?.cancel().catch(() => { });
			return { ok: false, error: tooLarge };
		}

		const notPdf = "The downloaded file is not a PDF";
		let bytes: Uint8Array;
		if (response.body) {
			const reader = response.body.getReader();
			const chunks: Uint8Array[] = [];
			let total = 0;
			for (; ;) {
				const { done, value } = await reader.read();
				if (done) break;
				chunks.push(value);
				total += value.byteLength;
				if (total > MAX_PDF_BYTES) {
					void reader.cancel().catch(() => { });
					return { ok: false, error: tooLarge };
				}
				if (chunks.length === 1 && total >= PDF_MAGIC.length && !hasPdfMagic(value)) {
					void reader.cancel().catch(() => { });
					return { ok: false, error: notPdf };
				}
			}
			bytes = new Uint8Array(total);
			let offset = 0;
			for (const chunk of chunks) {
				bytes.set(chunk, offset);
				offset += chunk.byteLength;
			}
		} else {
			bytes = new Uint8Array(await response.arrayBuffer());
			if (bytes.byteLength > MAX_PDF_BYTES) return { ok: false, error: tooLarge };
		}

		if (!hasPdfMagic(bytes)) return { ok: false, error: notPdf };
		return {
			ok: true,
			dataBase64: bytesToBase64(bytes),
			filename: derivePdfFilename(response, target.href),
			byteLength: bytes.byteLength,
		};
	} catch (err) {
		return {
			ok: false,
			error: `PDF download failed: ${err instanceof Error ? err.message : String(err)}`,
		};
	}
}

function buildCompactHead(doc: Document): string {
	const head = doc.head;
	if (!head) return "";
	const rawHead = head.innerHTML;
	if (byteLength(rawHead) <= MAX_HEAD_BYTES) {
		return rawHead;
	}

	// Preserve all scholarly & document metadata if `<head>` itself is bloated with huge inline CSS/JS.
	const kept: string[] = [];
	for (const child of Array.from(head.children)) {
		const tag = child.tagName.toUpperCase();
		if (tag === "TITLE" || tag === "META" || tag === "LINK" || tag === "BASE") {
			kept.push(child.outerHTML);
		} else if (tag === "SCRIPT") {
			const type = (child.getAttribute("type") || "").toLowerCase();
			if (type === "application/ld+json" || type === "application/json") {
				kept.push(child.outerHTML);
			}
		}
	}
	return truncateUtf8(kept.join("\n"), MAX_HEAD_BYTES);
}

function collectBodyMetadataSnippets(doc: Document): string {
	const body = doc.body;
	if (!body) return "";
	const snippets: string[] = [];
	let budget = 256 * 1024;

	// Preserve JSON-LD blocks placed in `<body>`.
	const jsonLdScripts = body.querySelectorAll<HTMLScriptElement>(
		'script[type="application/ld+json" i]',
	);
	for (const script of Array.from(jsonLdScripts)) {
		const html = script.outerHTML;
		const size = byteLength(html);
		if (size <= budget) {
			snippets.push(html);
			budget -= size;
		}
	}

	// Preserve COinS scholarly spans (`<span class="Z3988" title="...">`).
	const coinsSpans = body.querySelectorAll<HTMLSpanElement>("span.Z3988[title]");
	for (const span of Array.from(coinsSpans)) {
		const html = span.outerHTML;
		const size = byteLength(html);
		if (size <= budget) {
			snippets.push(html);
			budget -= size;
		}
	}

	return snippets.join("\n");
}

/** Strip bulky non-metadata tags (executable scripts, styles, inline SVGs) to shrink payloads 20-50x. */
function stripNonMetadataBloat(html: string): string {
	return html
		.replace(/<script\b([^>]*)>[\s\S]*?<\/script>/gi, (match, attrs: string) =>
			/type\s*=\s*["']application\/(?:ld\+)?json["']/i.test(attrs) ? match : "",
		)
		.replace(/<style\b[^>]*>[\s\S]*?<\/style>/gi, "")
		.replace(/<svg\b[^>]*>[\s\S]*?<\/svg>/gi, "")
		.replace(/<noscript\b[^>]*>[\s\S]*?<\/noscript>/gi, "");
}

function captureHtmlWithLimit(doc: Document): string | undefined {
	const root = doc.documentElement;
	if (!root) return undefined;

	const rawHtml = `<!DOCTYPE html>\n${root.outerHTML}`;
	const fullHtml = rawHtml.length > 65_536 ? stripNonMetadataBloat(rawHtml) : rawHtml;
	if (byteLength(fullHtml) <= MAX_HTML_BYTES) {
		return fullHtml;
	}

	const headHtml = buildCompactHead(doc);
	const bodyMetaHtml = collectBodyMetadataSnippets(doc);
	const prefix = `<!DOCTYPE html>\n<html><head>${headHtml}</head><body>${bodyMetaHtml}\n`;
	const suffix = "</body></html>";
	const overhead = byteLength(prefix) + byteLength(suffix);
	const remainingBudget = Math.max(0, MAX_HTML_BYTES - overhead);

	const mainSource =
		doc.querySelector("main") || doc.querySelector("article") || doc.body;
	const rawBody = mainSource ? mainSource.innerHTML : "";
	const bodyExcerpt = truncateUtf8(rawBody, remainingBudget);

	return `${prefix}${bodyExcerpt}${suffix}`;
}

/**
 * Clean-room DOM snapshot capture for Zinc.
 * Preserves `<head>`, JSON-LD, COinS, and main body excerpt safely within 2 MiB.
 */
export function capturePageSnapshot(
	doc: Document = document,
	win: Window = window,
): CapturedPage {
	const url = win.location.href;

	const canonicalEl =
		doc.querySelector<HTMLLinkElement>('link[rel="canonical" i]') ||
		doc.querySelector<HTMLMetaElement>('meta[property="og:url" i]');
	const canonicalRaw =
		canonicalEl?.getAttribute("href") ?? canonicalEl?.getAttribute("content");
	const canonicalUrl = resolveHttpUrl(canonicalRaw, url);

	const title =
		doc.title?.trim() ||
		doc.querySelector<HTMLMetaElement>('meta[name="citation_title" i]')?.content?.trim() ||
		doc.querySelector<HTMLMetaElement>('meta[property="og:title" i]')?.content?.trim() ||
		doc.querySelector("h1")?.textContent?.trim() ||
		url;

	const selection = win.getSelection?.()?.toString().trim() || undefined;
	const { isPdf, pdfUrl } = detectPdf(doc, url);
	const html = isPdf ? undefined : captureHtmlWithLimit(doc);

	const snapshot: CapturedPage = {
		url,
		title,
		isPdf,
	};
	if (canonicalUrl && canonicalUrl !== url) snapshot.canonicalUrl = canonicalUrl;
	if (html !== undefined) snapshot.html = html;
	if (selection) snapshot.selection = selection;
	if (pdfUrl) snapshot.pdfUrl = pdfUrl;

	return snapshot;
}

// ---------------------------------------------------------------------------
// Shadow-DOM Quiet Paper Toast
// ---------------------------------------------------------------------------

let activeToastRoot: ShadowRoot | null = null;
let dismissTimer: ReturnType<typeof setTimeout> | null = null;

function defaultToastDuration(status: ToastStatus): number {
	switch (status) {
		case "saving":
			return 8_000;
		case "error":
			return 5_000;
		case "duplicate":
		case "success":
		default:
			return 3_200;
	}
}

function statusAccent(status: ToastStatus): { color: string; symbol: string } {
	switch (status) {
		case "saving":
			return { color: "#8C6D46", symbol: "…" };
		case "success":
			return { color: "#1F7A4C", symbol: "✓" };
		case "duplicate":
			return { color: "#B45309", symbol: "•" };
		case "error":
			return { color: "#B91C1C", symbol: "!" };
	}
}

const TOAST_STYLES = `
:host {
	all: initial;
}
.toast {
	box-sizing: border-box;
	display: flex;
	align-items: flex-start;
	gap: 10px;
	min-width: 248px;
	max-width: 360px;
	padding: 11px 13px;
	border-radius: 8px;
	background: #FAF9F6;
	color: #1C1917;
	border: 1px solid rgba(28, 25, 23, 0.14);
	box-shadow: 0 8px 24px rgba(28, 25, 23, 0.12), 0 1px 2px rgba(28, 25, 23, 0.08);
	font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
	font-size: 13px;
	line-height: 1.38;
	pointer-events: auto;
	opacity: 0;
	transform: translateY(-6px);
	transition: opacity 160ms ease, transform 160ms ease;
}
.toast.visible {
	opacity: 1;
	transform: translateY(0);
}
.badge {
	flex: 0 0 auto;
	width: 20px;
	height: 20px;
	margin-top: 1px;
	border-radius: 999px;
	display: inline-flex;
	align-items: center;
	justify-content: center;
	color: #FFFFFF;
	font-size: 12px;
	font-weight: 700;
	line-height: 1;
}
.body {
	flex: 1 1 auto;
	min-width: 0;
}
.title {
	font-weight: 600;
	letter-spacing: -0.01em;
	color: inherit;
	word-break: break-word;
}
.detail {
	margin-top: 2px;
	font-size: 12px;
	color: #57534E;
	overflow: hidden;
	text-overflow: ellipsis;
	display: -webkit-box;
	-webkit-line-clamp: 2;
	-webkit-box-orient: vertical;
	word-break: break-word;
}
.close {
	flex: 0 0 auto;
	border: none;
	background: transparent;
	color: #78716C;
	cursor: pointer;
	padding: 2px 4px;
	margin: -2px -4px 0 0;
	border-radius: 4px;
	font-size: 15px;
	line-height: 1;
}
.close:hover {
	background: rgba(28, 25, 23, 0.07);
	color: #1C1917;
}
@media (prefers-color-scheme: dark) {
	.toast {
		background: #1F1E1C;
		color: #F5F5F4;
		border-color: rgba(245, 245, 244, 0.14);
		box-shadow: 0 10px 28px rgba(0, 0, 0, 0.42);
	}
	.detail {
		color: #A8A29E;
	}
	.close {
		color: #A8A29E;
	}
	.close:hover {
		background: rgba(245, 245, 244, 0.1);
		color: #F5F5F4;
	}
}
@media (prefers-reduced-motion: reduce) {
	.toast {
		transition: none;
		transform: none;
	}
}
`;

function ensureToastRoot(): ShadowRoot | null {
	if (typeof document === "undefined" || !document.documentElement) return null;
	const existing = document.getElementById(TOAST_HOST_ID);
	if (existing && activeToastRoot) {
		return activeToastRoot;
	}
	if (existing) {
		existing.remove();
	}

	const host = document.createElement("div");
	host.id = TOAST_HOST_ID;
	host.style.cssText =
		"all: initial; position: fixed; top: 16px; right: 16px; z-index: 2147483647; pointer-events: none;";
	const shadow = host.attachShadow({ mode: "closed" });
	const style = document.createElement("style");
	style.textContent = TOAST_STYLES;
	shadow.appendChild(style);

	const container = document.createElement("div");
	container.setAttribute("data-slot", "container");
	shadow.appendChild(container);

	document.documentElement.appendChild(host);
	activeToastRoot = shadow;
	return shadow;
}

export function dismissToast(): void {
	if (dismissTimer !== null) {
		clearTimeout(dismissTimer);
		dismissTimer = null;
	}
	const host = typeof document !== "undefined" ? document.getElementById(TOAST_HOST_ID) : null;
	if (host) host.remove();
	activeToastRoot = null;
}

export function showQuietPaperToast(msg: ToastMessage): void {
	const root = ensureToastRoot();
	if (!root) return;

	if (dismissTimer !== null) {
		clearTimeout(dismissTimer);
		dismissTimer = null;
	}

	const container = root.querySelector('[data-slot="container"]');
	if (!container) return;
	container.textContent = "";

	const { color, symbol } = statusAccent(msg.status);

	const card = document.createElement("div");
	card.className = "toast";
	card.setAttribute("role", "status");
	card.setAttribute("aria-live", "polite");

	const badge = document.createElement("span");
	badge.className = "badge";
	badge.style.backgroundColor = color;
	badge.textContent = symbol;

	const body = document.createElement("div");
	body.className = "body";

	const titleEl = document.createElement("div");
	titleEl.className = "title";
	titleEl.textContent = msg.title;
	body.appendChild(titleEl);

	if (msg.detail) {
		const detailEl = document.createElement("div");
		detailEl.className = "detail";
		detailEl.textContent = msg.detail;
		body.appendChild(detailEl);
	}

	const closeBtn = document.createElement("button");
	closeBtn.className = "close";
	closeBtn.type = "button";
	closeBtn.setAttribute("aria-label", "Dismiss notification");
	closeBtn.textContent = "×";
	closeBtn.addEventListener("click", () => dismissToast());

	card.appendChild(badge);
	card.appendChild(body);
	card.appendChild(closeBtn);
	container.appendChild(card);

	// Trigger enter animation on the next frame.
	if (typeof requestAnimationFrame === "function") {
		requestAnimationFrame(() => card.classList.add("visible"));
	} else {
		card.classList.add("visible");
	}

	const duration = msg.durationMs ?? defaultToastDuration(msg.status);
	if (duration > 0) {
		dismissTimer = setTimeout(() => {
			card.classList.remove("visible");
			dismissTimer = setTimeout(() => dismissToast(), 180);
		}, duration);
	}
}

export function installContentScript(): void {
	const g = globalThis as Record<string, unknown>;
	if (g[CONTENT_FLAG]) return;
	if (!globalThis.chrome?.runtime?.onMessage) return;
	g[CONTENT_FLAG] = true;

	globalThis.chrome.runtime.onMessage.addListener((raw, _sender, sendResponse) => {
		if (!raw || typeof raw !== "object") return false;
		const msg = raw as { type?: unknown };

		if (msg.type === "zinc:toast") {
			showQuietPaperToast(raw as ToastMessage);
			sendResponse({ ok: true });
			return false;
		}

		if (msg.type === "zinc:fetchPdfBytes") {
			const pdfUrl = "pdfUrl" in msg && typeof msg.pdfUrl === "string" ? msg.pdfUrl : "";
			void fetchPdfBytesInPage(pdfUrl).then(sendResponse);
			// Keep the message channel open for the async reply.
			return true;
		}

		if (msg.type === "zinc:extractSearchResults") {
			try {
				sendResponse({
					ok: true,
					items: extractSearchResults(document, window.location.href),
				});
			} catch (err) {
				sendResponse({
					ok: false,
					error: err instanceof Error ? err.message : String(err),
				});
			}
			return false;
		}

		if (msg.type === "zinc:capturePage") {
			try {
				const page = capturePageSnapshot(document, window);
				sendResponse({ ok: true, page });
			} catch (err) {
				sendResponse({
					ok: false,
					error: err instanceof Error ? err.message : String(err),
				});
			}
			return false;
		}

		return false;
	});
}

if (typeof window !== "undefined" && typeof document !== "undefined") {
	installContentScript();
}
