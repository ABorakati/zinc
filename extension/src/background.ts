// SPDX-License-Identifier: Apache-2.0

import { BROWSER_DB_PORT_NAME, DirectBrowserDbHost } from "./browser_db_host.ts";
import { iconKeyForItemType, labelForItemType, type ItemIconKey } from "./detect.ts";
import { MAX_SEARCH_RESULTS, type SearchResultCandidate } from "./multi_extract.ts";
import { TranslatorManager } from "./translators.ts";
import { ZincTransport } from "./transport.ts";
import {
	DEFAULT_SETTINGS,
	MAX_RECENT_SAVES,
	STORAGE_KEY_RECENT_SAVES,
	STORAGE_KEY_SETTINGS,
	normalizeNativeHostName,
	type ActiveTabSummary,
	type CapturedPage,
	type ChromeContextMenuInfo,
	type ChromeMessageSender,
	type ChromeTab,
	type BatchSaveResponse,
	type DbPingMessage,
	type ExtensionSettings,
	type GetSearchResultsResponse,
	type MatchedTranslatorSummary,
	type PopupState,
	type PortLike,
	type RecentSave,
	type SaveResult,
	type SettingsMode,
	type ToastMessage,
} from "./types.ts";

const OFFSCREEN_PATH = "library/offscreen.html";
/** How long `{ zincEnsureDb }` waits for the offscreen page to start listening before it fails. */
const OFFSCREEN_LISTEN_TIMEOUT_MS = 10_000;
const OFFSCREEN_LISTEN_POLL_MS = 25;
const DB_WORKER_PATH = "library/db-worker.js";
const LIBRARY_PAGE_PATH = "library/library.html";

const STORAGE_ALLOWED_KEYS = new Set(["zincZoteroApiKey", "zincTestZoteroApiBase"]);
const STORAGE_WRITABLE_KEYS = new Set(["zincZoteroApiKey"]);

const MENU_SAVE_PAGE = "zinc-save-page";
const MENU_SAVE_LINK = "zinc-save-link";
const MENU_SAVE_SELECTION = "zinc-save-selection";

const BADGE_GREEN = "#1F7A4C";
const BADGE_RED = "#B91C1C";

const DEFAULT_ACTION_ICON_PATHS: Record<string, string> = {
	"16": "assets/icon-16.png",
	"32": "assets/icon-32.png",
	"48": "assets/icon-48.png",
	"128": "assets/icon-128.png",
};

interface TabPageDetection {
	url: string;
	itemType: string;
	iconKey: ItemIconKey;
	label: string;
	isPdf: boolean;
	hasPdf: boolean;
	canonicalUrl?: string;
	doi?: string;
	pmid?: string;
	arxivId?: string;
	/** Library match for this page; `null` = looked up, not found. */
	existingItem?: ExistingItemLike | null;
}

const MAX_PDF_BYTES = 50 * 1024 * 1024;
const MAX_FAVICON_URL_CHARS = 2048;
const MAX_FAVICON_DATA_URI_CHARS = 96 * 1024;
const PNG_DATA_URI_PREFIX = "data:image/png;base64,";

/**
 * Sanitize a browser tab's `favIconUrl` before forwarding it to Zinc.
 * Allows remote `http(s)://` icon URLs (excluding loopback hosts) up to 2048 chars
 * and `data:image/png;base64,...` URIs up to 96 KiB.
 */
export function sanitizeFavIconUrl(raw?: string): string | undefined {
	if (typeof raw !== "string") return undefined;
	const trimmed = raw.trim();
	if (!trimmed) return undefined;

	if (trimmed.slice(0, PNG_DATA_URI_PREFIX.length).toLowerCase() === PNG_DATA_URI_PREFIX) {
		if (
			trimmed.length <= MAX_FAVICON_DATA_URI_CHARS &&
			trimmed.length > PNG_DATA_URI_PREFIX.length
		) {
			return trimmed;
		}
		return undefined;
	}

	if (trimmed.length > MAX_FAVICON_URL_CHARS) return undefined;

	let parsed: URL;
	try {
		parsed = new URL(trimmed);
	} catch {
		return undefined;
	}

	if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
		return undefined;
	}

	const host = parsed.hostname.toLowerCase();
	if (
		!host ||
		host === "localhost" ||
		host.endsWith(".localhost") ||
		host === "127.0.0.1" ||
		host === "[::1]" ||
		host === "::1"
	) {
		return undefined;
	}

	return trimmed;
}

let creatingOffscreen: Promise<void> | null = null;
const badgeTimers = new Map<string, ReturnType<typeof setTimeout>>();
const tabDetections = new Map<number, TabPageDetection>();

export function actionIconPathsForItemType(itemType: string | undefined): Record<string, string> {
	const key = iconKeyForItemType(itemType);
	return {
		"16": `assets/types/${key}-16.png`,
		"32": `assets/types/${key}-32.png`,
	};
}

function updateTabActionAppearance(tabId: number, detection: TabPageDetection): void {
	const action = globalThis.chrome?.action;
	if (!action) return;
	const path = actionIconPathsForItemType(detection.itemType);
	const suffix =
		detection.hasPdf && !detection.isPdf ? `${detection.label} + PDF` : detection.label;
	const title = detection.existingItem
		? inLibraryTitle(detection.existingItem)
		: `Save to Zinc (${suffix})`;
	try {
		void action.setIcon?.({ tabId, path });
		void action.setTitle?.({ tabId, title });
	} catch {
		// Tab may already have closed.
	}
}

function inLibraryTitle(existing: ExistingItemLike): string {
	return `In Zinc: ${existing.title}${existing.pdfAttachment ? " (PDF attached)" : ""}`;
}

function resetTabActionAppearance(tabId: number): void {
	tabDetections.delete(tabId);
	const action = globalThis.chrome?.action;
	if (!action) return;
	try {
		void action.setIcon?.({ tabId, path: DEFAULT_ACTION_ICON_PATHS });
		void action.setTitle?.({ tabId, title: "Save to Zinc" });
		void action.setBadgeText({ tabId, text: "" });
	} catch {
		// Tab may already have closed.
	}
}

export const directBrowserDbHost = new DirectBrowserDbHost();

/** Returns true when the Chromium `chrome.offscreen` API is available in this browser. */
export function hasOffscreenApi(): boolean {
	const offscreen = globalThis.chrome?.offscreen;
	return Boolean(offscreen && typeof offscreen.createDocument === "function");
}

/**
 * Returns true when this browser lacks `chrome.offscreen` (such as Firefox MV3)
 * and can host `library/db-worker.js` directly in the background page.
 */
export function canUseDirectBrowserDb(): boolean {
	if (hasOffscreenApi()) return false;
	const runtime = globalThis.chrome?.runtime;
	return Boolean(
		directBrowserDbHost.canHost() &&
		runtime &&
		typeof runtime.getURL === "function",
	);
}

/**
 * Open a `zinc-db` port for the background transport. Uses the in-process loopback port
 * when hosting the database worker directly (Firefox MV3 background page cannot
 * `runtime.connect` to itself), otherwise falls back to `chrome.runtime.connect`.
 */
export function connectBrowserDbPort(): PortLike {
	if (directBrowserDbHost.isActive()) {
		return directBrowserDbHost.connectLocalPort();
	}
	const runtime = globalThis.chrome?.runtime;
	if (!runtime?.connect) {
		throw new Error("Extension runtime port API is unavailable");
	}
	return runtime.connect({ name: BROWSER_DB_PORT_NAME });
}

/**
 * Ensure the browser library database host is running.
 * Implements the `{ zincEnsureDb: true }` contract in `CONTRACT.md`:
 *
 * 1. Chromium MV3: creates the `library/offscreen.html` offscreen document, and returns only once its
 *    page answers `{ zincDbPing: true }`, so that `runtime.connect({ name: "zinc-db" })` works right after.
 * 2. Firefox MV3 (no `chrome.offscreen`, `Worker` available in background page):
 *    hosts `library/db-worker.js` directly via `directBrowserDbHost`.
 * 3. Neither available: fails gracefully with a clear, actionable error.
 */
export async function ensureOffscreenDocument(
	listenTimeoutMs = OFFSCREEN_LISTEN_TIMEOUT_MS,
): Promise<void> {
	if (hasOffscreenApi()) {
		const offscreen = globalThis.chrome!.offscreen!;
		if (!(typeof offscreen.hasDocument === "function" && (await offscreen.hasDocument()))) {
			creatingOffscreen ??= offscreen
				.createDocument({
					url: OFFSCREEN_PATH,
					reasons: ["WORKERS"],
					justification: "Zinc library database",
				})
				.catch((err) => {
					const msg = String(err instanceof Error ? err.message : err);
					if (!/single offscreen|already exists/i.test(msg)) {
						throw err;
					}
				})
				.finally(() => {
					creatingOffscreen = null;
				});
			await creatingOffscreen;
		}
		await waitForOffscreenListener(listenTimeoutMs);
		return;
	}

	if (canUseDirectBrowserDb()) {
		const runtime = globalThis.chrome!.runtime;
		await directBrowserDbHost.ensureStarted(runtime.getURL(DB_WORKER_PATH), runtime);
		return;
	}

	throw new Error(
		"Offscreen API is not available in this browser (for example Firefox). Connect to Zinc Desktop or open the Zinc Library tab instead.",
	);
}

/**
 * Wait until the offscreen page answers `{ zincDbPing: true }`. `offscreen.js` does that only after it has registered its
 * `zinc-db` `onConnect` listener.
 *
 * `hasDocument()` cannot stand in for this: Chromium reports the document as soon as it starts creating it, about 20 ms
 * before the page runs any script. A second caller, or a service worker that restarted during creation, would answer ok
 * to a connect that then fails with "Receiving end does not exist". While the page is not there yet the ping rejects,
 * or resolves with nothing when another extension page is open and has a message listener.
 */
async function waitForOffscreenListener(timeoutMs: number): Promise<void> {
	const runtime = globalThis.chrome!.runtime;
	const deadline = Date.now() + timeoutMs;
	let lastError = "no answer";
	for (;;) {
		try {
			const ping: DbPingMessage = { zincDbPing: true };
			const reply = await runtime.sendMessage<{ ok?: boolean } | undefined>(ping);
			if (reply?.ok === true) return;
		} catch (err) {
			lastError = err instanceof Error ? err.message : String(err);
		}
		if (Date.now() >= deadline) {
			throw new Error(`The browser library did not start (${lastError}). Restart the browser and try again.`);
		}
		await new Promise<void>((resolve) => setTimeout(resolve, OFFSCREEN_LISTEN_POLL_MS));
	}
}

/** Local mirrors of the library-lookup shapes shared with `types.ts` / `transport.ts`. */
interface ExistingPdfAttachmentLike {
	key: string;
	title: string;
	contentType: string;
	hasFile: boolean;
}

interface ExistingItemLike {
	key: string;
	title: string;
	itemType: string;
	collections: string[];
	pdfAttachment?: ExistingPdfAttachmentLike;
}

interface ExistingItemQuery {
	url?: string;
	canonicalUrl?: string;
	doi?: string;
	pmid?: string;
	arxiv?: string;
}

type TransportOpenResult<T> = ({ ok: true } & T) | { ok: false; error: string };

/** Optional transport methods for the in-library UI; absent on older transports. */
interface LibraryTransportMethods {
	lookupExistingItem(
		settings: ExtensionSettings,
		query: ExistingItemQuery,
	): Promise<ExistingItemLike | null>;
	attachPdfBytes(
		settings: ExtensionSettings,
		parentKey: string,
		pdf: { filename: string; dataBase64: string },
	): Promise<{ ok: true; attachmentKey: string } | { ok: false; error: string }>;
	saveDirectPdf(
		settings: ExtensionSettings,
		pdf: { url: string; title?: string; filename: string; dataBase64: string },
		options?: { collectionKey?: string; tags?: string[]; includePdf?: boolean },
	): Promise<SaveResult>;
	enrichSparseParentFromPdf(
		settings: ExtensionSettings,
		parentKey: string,
		attachmentKey: string,
		pdfUrl: string,
		dataBase64?: string,
	): Promise<{ title: string; itemType: string } | null>;
	retrieveMetadataForAttachments(
		settings: ExtensionSettings,
		attachmentKeys: string[],
	): Promise<{
		ok: boolean;
		mode: string;
		found: number;
		failed: number;
		parentKey?: string;
		title?: string;
		itemType?: string;
		error?: string;
	}>;
	retrieveMetadataForParentFromPdf(
		settings: ExtensionSettings,
		parentKey: string,
		attachmentKey: string,
	): Promise<{
		ok: boolean;
		mode: string;
		found: number;
		failed: number;
		parentKey?: string;
		title?: string;
		itemType?: string;
		error?: string;
	}>;
	saveIdentifierWithBrowserFallback(
		settings: ExtensionSettings,
		identifier: string,
		options?: { collectionKey?: string; tags?: string[] },
	): Promise<SaveResult>;
	openAttachment(
		settings: ExtensionSettings,
		itemKey: string,
		attachmentKey: string,
	): Promise<
		TransportOpenResult<{ openedInApp?: boolean; openUrl?: string; pdfBase64?: string }>
	>;
	revealItem(
		settings: ExtensionSettings,
		itemKey: string,
		attachmentKey?: string,
	): Promise<TransportOpenResult<{ openedInApp?: boolean; openLibrary?: boolean }>>;
}

export const transport: ZincTransport & Partial<LibraryTransportMethods> = new ZincTransport({
	ensureBrowserDb: () => ensureOffscreenDocument(),
	connectBrowserDb: () => connectBrowserDbPort(),
	onApiToken: (token) => {
		void saveSettings({ apiToken: token });
	},
});

const translatorManager = new TranslatorManager();

// ---------------------------------------------------------------------------
// Settings & Recent Saves Storage
// ---------------------------------------------------------------------------

function sanitizeSettings(raw: unknown): ExtensionSettings {
	const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
	const modeRaw = obj.mode;
	const mode: SettingsMode =
		modeRaw === "auto" ||
			modeRaw === "desktop" ||
			modeRaw === "native" ||
			modeRaw === "browser"
			? modeRaw
			: DEFAULT_SETTINGS.mode;

	const portNum = Number(obj.desktopPort);
	const desktopPort =
		Number.isInteger(portNum) && portNum >= 1 && portNum <= 65535
			? portNum
			: DEFAULT_SETTINGS.desktopPort;

	const nativeHostName =
		typeof obj.nativeHostName === "string" && obj.nativeHostName.trim().length > 0
			? normalizeNativeHostName(obj.nativeHostName)
			: DEFAULT_SETTINGS.nativeHostName;

	const defaultCollectionKey =
		typeof obj.defaultCollectionKey === "string"
			? obj.defaultCollectionKey.trim()
			: DEFAULT_SETTINGS.defaultCollectionKey;

	const autoAttachPdf =
		typeof obj.autoAttachPdf === "boolean"
			? obj.autoAttachPdf
			: DEFAULT_SETTINGS.autoAttachPdf;

	const showPageToast =
		typeof obj.showPageToast === "boolean"
			? obj.showPageToast
			: DEFAULT_SETTINGS.showPageToast;

	const autoDownloadTranslators =
		typeof obj.autoDownloadTranslators === "boolean"
			? obj.autoDownloadTranslators
			: DEFAULT_SETTINGS.autoDownloadTranslators;

	const apiToken =
		typeof obj.apiToken === "string" ? obj.apiToken.trim() : "";

	return {
		mode,
		desktopPort,
		nativeHostName,
		defaultCollectionKey,
		autoAttachPdf,
		showPageToast,
		autoDownloadTranslators,
		...(apiToken ? { apiToken } : {}),
	};
}

export async function loadSettings(): Promise<ExtensionSettings> {
	const storage = globalThis.chrome?.storage?.local;
	if (!storage) return { ...DEFAULT_SETTINGS };
	const stored = await storage.get(STORAGE_KEY_SETTINGS);
	return sanitizeSettings(stored[STORAGE_KEY_SETTINGS]);
}

export async function saveSettings(
	patch: Partial<ExtensionSettings>,
): Promise<ExtensionSettings> {
	const prev = await loadSettings();
	const next = sanitizeSettings({ ...prev, ...patch });
	const storage = globalThis.chrome?.storage?.local;
	if (storage) {
		await storage.set({ [STORAGE_KEY_SETTINGS]: next });
	}
	if (prev.nativeHostName !== next.nativeHostName || prev.mode !== next.mode) {
		transport.dispose();
	}
	return next;
}

export async function loadRecentSaves(): Promise<RecentSave[]> {
	const storage = globalThis.chrome?.storage?.local;
	if (!storage) return [];
	const stored = await storage.get(STORAGE_KEY_RECENT_SAVES);
	const list = stored[STORAGE_KEY_RECENT_SAVES];
	if (!Array.isArray(list)) return [];
	return list.slice(0, MAX_RECENT_SAVES) as RecentSave[];
}

export async function recordRecentSave(entry: RecentSave): Promise<RecentSave[]> {
	const existing = await loadRecentSaves();
	const filtered = existing.filter((item) => item.key !== entry.key);
	const updated = [entry, ...filtered].slice(0, MAX_RECENT_SAVES);
	const storage = globalThis.chrome?.storage?.local;
	if (storage) {
		await storage.set({ [STORAGE_KEY_RECENT_SAVES]: updated });
	}
	return updated;
}

// ---------------------------------------------------------------------------
// Badge & Toast Feedback
// ---------------------------------------------------------------------------

function flashBadge(ok: boolean, tabId?: number): void {
	const action = globalThis.chrome?.action;
	if (!action) return;

	const key = tabId !== undefined ? `tab:${tabId}` : "global";
	const prev = badgeTimers.get(key);
	if (prev) clearTimeout(prev);

	const target = tabId !== undefined ? { tabId } : {};
	try {
		void action.setBadgeBackgroundColor({
			...target,
			color: ok ? BADGE_GREEN : BADGE_RED,
		});
		void action.setBadgeTextColor?.({ ...target, color: "#FFFFFF" });
		void action.setBadgeText({ ...target, text: ok ? "✓" : "!" });
	} catch {
		return;
	}

	const timer = setTimeout(() => {
		badgeTimers.delete(key);
		try {
			// Fall back to the persistent in-library check mark once the flash ends.
			const inLibrary = tabId !== undefined && Boolean(tabDetections.get(tabId)?.existingItem);
			if (inLibrary) {
				void action.setBadgeBackgroundColor({ ...target, color: BADGE_GREEN });
			}
			void action.setBadgeText({ ...target, text: inLibrary ? "✓" : "" });
		} catch {
			// tab may already be closed
		}
	}, ok ? 2_500 : 3_000);
	badgeTimers.set(key, timer);
}

/**
 * Record the library match for a tab and sync the persistent green check badge and tooltip.
 * A running save flash keeps its badge; its timer restores the check mark when it ends.
 */
function applyExistingState(tabId: number, existing: ExistingItemLike | null): void {
	const detection = tabDetections.get(tabId);
	if (detection) detection.existingItem = existing;

	const action = globalThis.chrome?.action;
	if (!action) return;
	const flashing = badgeTimers.has(`tab:${tabId}`);
	try {
		if (existing) {
			if (!flashing) {
				void action.setBadgeBackgroundColor({ tabId, color: BADGE_GREEN });
				void action.setBadgeTextColor?.({ tabId, color: "#FFFFFF" });
				void action.setBadgeText({ tabId, text: "✓" });
			}
			void action.setTitle?.({ tabId, title: inLibraryTitle(existing) });
		} else {
			if (!flashing) void action.setBadgeText({ tabId, text: "" });
			if (detection) updateTabActionAppearance(tabId, detection);
			else void action.setTitle?.({ tabId, title: "Save to Zinc" });
		}
	} catch {
		// Tab may already have closed.
	}
}

async function lookupExistingItem(
	settings: ExtensionSettings,
	query: ExistingItemQuery,
): Promise<ExistingItemLike | null> {
	if (typeof transport.lookupExistingItem !== "function") return null;
	try {
		return (await transport.lookupExistingItem(settings, query)) ?? null;
	} catch {
		return null;
	}
}

function existingQueryFor(url: string, detection?: TabPageDetection): ExistingItemQuery {
	return {
		url,
		...(detection?.canonicalUrl ? { canonicalUrl: detection.canonicalUrl } : {}),
		...(detection?.doi ? { doi: detection.doi } : {}),
		...(detection?.pmid ? { pmid: detection.pmid } : {}),
		...(detection?.arxivId ? { arxiv: detection.arxivId } : {}),
	};
}

async function refreshExistingForTab(tabId: number, url: string): Promise<void> {
	const detection = tabDetections.get(tabId);
	if (!detection || detection.url !== url) return;
	const settings = await loadSettings();
	const existing = await lookupExistingItem(settings, existingQueryFor(url, detection));
	if (tabDetections.get(tabId)?.url !== url) return;
	applyExistingState(tabId, existing);
}

function describeError(err: unknown): string {
	return err instanceof Error ? err.message : String(err);
}

function base64FromBytes(bytes: Uint8Array): string {
	let binary = "";
	const chunk = 0x8000;
	for (let i = 0; i < bytes.length; i += chunk) {
		binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
	}
	return btoa(binary);
}

function hasPdfMagic(bytes: Uint8Array): boolean {
	const head = bytes.subarray(0, 1024);
	for (let i = 0; i + 5 <= head.length; i++) {
		if (
			head[i] === 0x25 &&
			head[i + 1] === 0x50 &&
			head[i + 2] === 0x44 &&
			head[i + 3] === 0x46 &&
			head[i + 4] === 0x2d
		) {
			return true;
		}
	}
	return false;
}

function pdfFilenameFor(pdfUrl: string): string {
	let name = "";
	try {
		name = decodeURIComponent(new URL(pdfUrl).pathname.split("/").filter(Boolean).pop() ?? "");
	} catch {
		// Fall through to the default name.
	}
	name = name.replace(/[^\w.\- ()]+/g, "_").trim();
	if (!name) return "document.pdf";
	return /\.pdf$/i.test(name) ? name : `${name}.pdf`;
}

type PdfBytesResult =
	| { ok: true; dataBase64: string; filename: string }
	| { ok: false; error: string };

/** Fetch the PDF inside the page so the browser session's cookies and Referer apply. */
async function fetchPdfViaContentScript(tabId: number, pdfUrl: string): Promise<PdfBytesResult> {
	const tabs = globalThis.chrome?.tabs;
	if (!tabs) return { ok: false, error: "Tabs API is unavailable" };
	if (!(await ensureContentScript(tabId))) {
		return { ok: false, error: "Could not reach the page to download the PDF" };
	}
	try {
		const res = (await tabs.sendMessage(tabId, { type: "zinc:fetchPdfBytes", pdfUrl })) as
			| {
				ok?: boolean;
				dataBase64?: string;
				filename?: string;
				error?: string;
			}
			| undefined;
		if (res?.ok && typeof res.dataBase64 === "string" && res.dataBase64.length > 0) {
			return {
				ok: true,
				dataBase64: res.dataBase64,
				filename: res.filename || pdfFilenameFor(pdfUrl),
			};
		}
		return { ok: false, error: res?.error || "The page could not download the PDF" };
	} catch (err) {
		return { ok: false, error: describeError(err) };
	}
}

function pdfFilenameFromResponse(res: Response, pdfUrl: string): string {
	const cd = res.headers.get("content-disposition");
	if (cd) {
		const star = /filename\*\s*=\s*([^']*)'[^']*'([^;]+)/i.exec(cd);
		const raw = star?.[2]
			? (() => {
					try {
						return decodeURIComponent(star[2].trim().replace(/^"|"$/g, ""));
					} catch {
						return star[2].trim().replace(/^"|"$/g, "");
					}
				})()
			: /filename\s*=\s*(?:"([^"]*)"|([^;]+))/i.exec(cd)?.[1] ??
				/filename\s*=\s*(?:"([^"]*)"|([^;]+))/i.exec(cd)?.[2];
		if (raw) {
			const clean = raw
				.split(/[\\/]/)
				.pop()!
				.replace(/[^\w.\- ()]+/g, "_")
				.trim();
			if (clean) return /\.pdf$/i.test(clean) ? clean : `${clean}.pdf`;
		}
	}
	return pdfFilenameFor(pdfUrl);
}

/** Cross-origin / PDF viewer fallback: fetch from the service worker with browser cookies. */
async function fetchPdfInBackground(pdfUrl: string): Promise<PdfBytesResult> {
	try {
		const res = await fetch(pdfUrl, {
			credentials: "include",
			headers: { Accept: "application/pdf, */*;q=0.5" },
		});
		if (!res.ok) return { ok: false, error: `PDF download failed (HTTP ${res.status})` };
		const declared = Number(res.headers.get("content-length"));
		if (Number.isFinite(declared) && declared > MAX_PDF_BYTES) {
			return { ok: false, error: "PDF is larger than 50 MiB" };
		}
		const bytes = new Uint8Array(await res.arrayBuffer());
		if (bytes.length > MAX_PDF_BYTES) return { ok: false, error: "PDF is larger than 50 MiB" };
		if (!hasPdfMagic(bytes)) return { ok: false, error: "The link did not return a PDF file" };
		return {
			ok: true,
			dataBase64: base64FromBytes(bytes),
			filename: pdfFilenameFromResponse(res, pdfUrl),
		};
	} catch (err) {
		return { ok: false, error: describeError(err) };
	}
}

/**
 * Zotero-style PDF capture: download with the browser session first, then from the service
 * worker, and upload the verified bytes to the library as a child attachment of `parentKey`.
 */
async function fetchPdfBytesForTab(
	tabId: number | undefined,
	pdfUrl: string,
): Promise<PdfBytesResult> {
	let fetched: PdfBytesResult =
		tabId !== undefined
			? await fetchPdfViaContentScript(tabId, pdfUrl)
			: { ok: false, error: "No tab to download the PDF from" };
	if (!fetched.ok) fetched = await fetchPdfInBackground(pdfUrl);
	return fetched;
}

async function attachPrefetchedPdf(
	settings: ExtensionSettings,
	parentKey: string,
	fetchedPromise: Promise<PdfBytesResult>,
): Promise<{ ok: true; attachmentKey: string } | { ok: false; error: string }> {
	if (typeof transport.attachPdfBytes !== "function") {
		return { ok: false, error: "This Zinc connection cannot upload PDFs yet" };
	}
	const fetched = await fetchedPromise;
	if (!fetched.ok) return { ok: false, error: fetched.error };

	const uploaded = await transport.attachPdfBytes(settings, parentKey, {
		filename: fetched.filename,
		dataBase64: fetched.dataBase64,
	});
	return uploaded.ok
		? { ok: true, attachmentKey: uploaded.attachmentKey }
		: { ok: false, error: uploaded.error };
}

async function fetchAndAttachPdfForTab(
	settings: ExtensionSettings,
	tabId: number | undefined,
	parentKey: string,
	pdfUrl: string,
): Promise<{ ok: true; attachmentKey: string } | { ok: false; error: string }> {
	return attachPrefetchedPdf(settings, parentKey, fetchPdfBytesForTab(tabId, pdfUrl));
}

type SaveOk = Extract<SaveResult, { ok: true }>;

/** Attachment key reported by the transport when it attached the PDF itself. */
function pdfAttachmentKeyOf(result: SaveOk): string | undefined {
	return "pdfAttachmentKey" in result && typeof result.pdfAttachmentKey === "string"
		? result.pdfAttachmentKey
		: undefined;
}

function pdfUrlFromTranslatorItem(item: Record<string, unknown> | undefined): string | undefined {
	const attachments = item?.attachments;
	if (!Array.isArray(attachments)) return undefined;
	for (const att of attachments) {
		if (!att || typeof att !== "object") continue;
		const a = att as { url?: unknown; mimeType?: unknown; contentType?: unknown };
		const mime = String(a.mimeType ?? a.contentType ?? "").toLowerCase();
		if (typeof a.url === "string" && /^https?:/i.test(a.url) && mime === "application/pdf") {
			return a.url;
		}
	}
	return undefined;
}

function isCapturableUrl(url: string | undefined): url is string {
	if (!url) return false;
	return /^(https?|file):/i.test(url);
}

function looksLikePdfUrl(url: string): boolean {
	try {
		const parsed = new URL(url);
		const path = parsed.pathname.toLowerCase();
		if (
			/\.pdf$/i.test(path) ||
			path.includes("/pdf/") ||
			path.endsWith("/pdf") ||
			path.includes("/pdfdirect/") ||
			path.includes("/pdfs/") ||
			path.includes("/action/showpdf")
		) {
			return true;
		}
		return (
			parsed.searchParams.get("download")?.toLowerCase() === "pdf" ||
			parsed.searchParams.get("type")?.toLowerCase() === "pdf"
		);
	} catch {
		return /\.pdf(\?|#|$)/i.test(url);
	}
}

async function ensureContentScript(tabId: number): Promise<boolean> {
	const scripting = globalThis.chrome?.scripting;
	if (!scripting) return false;
	try {
		await scripting.executeScript({
			target: { tabId },
			files: ["content.js"],
		});
		return true;
	} catch {
		return false;
	}
}

async function sendTabToast(
	tabId: number | undefined,
	settings: ExtensionSettings,
	toast: Omit<ToastMessage, "type">,
): Promise<void> {
	if (!settings.showPageToast || tabId === undefined) return;
	const tabs = globalThis.chrome?.tabs;
	if (!tabs) return;
	try {
		await tabs.sendMessage(tabId, { type: "zinc:toast", ...toast });
	} catch {
		// Content script may not be injectable (e.g. PDF viewer or restricted page).
	}
}

async function resolveTab(tabId?: number): Promise<ChromeTab | undefined> {
	const tabs = globalThis.chrome?.tabs;
	if (!tabs) return undefined;
	if (tabId !== undefined) {
		try {
			return await tabs.get(tabId);
		} catch {
			return undefined;
		}
	}
	const active = await tabs.query({ active: true, currentWindow: true });
	return active[0];
}

async function captureTabSnapshotWithProbe(tab: ChromeTab): Promise<{
	page: CapturedPage;
	probedPdf?: { dataBase64: string; filename: string };
}> {
	const url = tab.url || "";
	const detected = tab.id !== undefined ? tabDetections.get(tab.id) : undefined;
	const detectedIsPdf = Boolean(detected && detected.url === url && detected.isPdf);
	const urlLooksPdf = detectedIsPdf || looksLikePdfUrl(url);
	const fallback: CapturedPage = {
		url,
		title: tab.title || url,
		isPdf: urlLooksPdf,
		...(urlLooksPdf ? { pdfUrl: url } : {}),
	};

	if (tab.id === undefined) return { page: fallback };

	const injected = await ensureContentScript(tab.id);
	if (injected && globalThis.chrome?.tabs) {
		try {
			const res = (await globalThis.chrome.tabs.sendMessage(tab.id, {
				type: "zinc:capturePage",
			})) as { ok?: boolean; page?: CapturedPage } | undefined;
			if (res?.ok && res.page && res.page.url) {
				if (detectedIsPdf && !res.page.isPdf) {
					return { page: { ...res.page, isPdf: true, pdfUrl: res.page.pdfUrl || url } };
				}
				return { page: res.page };
			}
		} catch {
			// Fall back to basic tab metadata (e.g. built-in PDF viewer)
		}
	}

	// Built-in browser PDF viewers block content-script injection. When the URL does not end
	// in `.pdf`, probe in the background so direct PDFs at arbitrary URLs are still captured as PDFs.
	if (!injected && !urlLooksPdf && /^https?:/i.test(url)) {
		const probed = await fetchPdfInBackground(url);
		if (probed.ok) {
			return {
				page: { ...fallback, isPdf: true, pdfUrl: url },
				probedPdf: { dataBase64: probed.dataBase64, filename: probed.filename },
			};
		}
	}

	return { page: fallback };
}

async function captureTabSnapshot(tab: ChromeTab): Promise<CapturedPage> {
	return (await captureTabSnapshotWithProbe(tab)).page;
}

// ---------------------------------------------------------------------------
// Core Save & Library Actions
// ---------------------------------------------------------------------------

async function handleGetState(tabId?: number): Promise<PopupState> {
	const [settings, recentSaves, tab] = await Promise.all([
		loadSettings(),
		loadRecentSaves(),
		resolveTab(tabId),
	]);

	const detected = tab?.id !== undefined ? tabDetections.get(tab.id) : undefined;
	const effectiveUrl = tab?.url || detected?.url;
	const detectedMatchesTab = Boolean(detected && effectiveUrl && detected.url === effectiveUrl);

	const [collectionsRes, existingItem] = await Promise.all([
		transport.listCollections(settings),
		tab && isCapturableUrl(effectiveUrl)
			? lookupExistingItem(
				settings,
				existingQueryFor(effectiveUrl, detectedMatchesTab ? detected : undefined),
			)
			: Promise.resolve(null),
	]);
	if (tab?.id !== undefined && isCapturableUrl(effectiveUrl)) {
		applyExistingState(tab.id, existingItem);
	}

	const activeTabIsPdf =
		(detectedMatchesTab && Boolean(detected?.isPdf)) ||
		(effectiveUrl ? looksLikePdfUrl(effectiveUrl) : false);
	const activeTab: ActiveTabSummary | undefined = tab
		? {
			id: tab.id,
			url: effectiveUrl,
			title: tab.title,
			favIconUrl: tab.favIconUrl,
			isPdf: activeTabIsPdf,
			...(detectedMatchesTab && detected
				? {
					detectedItemType: detected.itemType,
					detectedLabel: detected.label,
					hasPdf: detected.hasPdf,
				}
				: activeTabIsPdf
					? {
						detectedItemType: "pdf",
						detectedLabel: "PDF Document",
						hasPdf: true,
					}
					: {}),
			...(existingItem ? { existingItem } : {}),
		}
		: undefined;

	return {
		ok: true,
		mode: collectionsRes.mode,
		desktopVersion: collectionsRes.desktopVersion,
		collections: collectionsRes.collections,
		recentSaves,
		activeTab,
		settings,
		...(collectionsRes.error ? { error: collectionsRes.error } : {}),
	};
}

async function handleSaveCurrentTab(opts: {
	tabId?: number;
	collectionKey?: string;
	tags?: string[];
	includePdf?: boolean;
	/** The open popup shows its own result, so no in-page toast is sent. */
	fromPopup?: boolean;
}): Promise<SaveResult> {
	const settings = await loadSettings();
	const tab = await resolveTab(opts.tabId);
	const toast: typeof sendTabToast = opts.fromPopup === true ? async () => { } : sendTabToast;

	if (!tab || !isCapturableUrl(tab.url)) {
		const error = "Cannot save browser internal or empty pages.";
		flashBadge(false, tab?.id);
		return { ok: false, error };
	}

	const { page: captured, probedPdf } = await captureTabSnapshotWithProbe(tab);
	const favIconUrl = sanitizeFavIconUrl(tab.favIconUrl);
	const page: CapturedPage = { ...captured };
	if (favIconUrl) {
		page.favIconUrl = favIconUrl;
	} else {
		delete page.favIconUrl;
	}
	await toast(tab.id, settings, {
		status: "saving",
		title: "Saving to Zinc…",
		detail: page.title,
	});

	// `""` is an explicit "My Library" choice from the popup; only an omitted key (context menu,
	// shortcut) inherits the configured default collection.
	const collectionKey =
		opts.collectionKey !== undefined ? opts.collectionKey : settings.defaultCollectionKey;
	// A direct PDF opened in the browser attaches and retrieves metadata by default unless the
	// caller explicitly opted out (`includePdf: false`).
	const wantsPdf =
		opts.includePdf !== undefined ? opts.includePdf : (page.isPdf ? true : settings.autoAttachPdf);
	const directPagePdfUrl = wantsPdf ? page.pdfUrl || (page.isPdf ? page.url : undefined) : undefined;
	let result: SaveResult | null = null;
	let prefetchedPdfPromise: Promise<PdfBytesResult> | null = null;

	if (page.isPdf && wantsPdf && directPagePdfUrl && typeof transport.saveDirectPdf === "function") {
		const fetchedPdf: PdfBytesResult = probedPdf
			? { ok: true, dataBase64: probedPdf.dataBase64, filename: probedPdf.filename }
			: await fetchPdfBytesForTab(tab.id, directPagePdfUrl);
		if (fetchedPdf.ok) {
			const directRes = await transport.saveDirectPdf(
				settings,
				{
					url: page.url,
					title: page.title,
					filename: fetchedPdf.filename,
					dataBase64: fetchedPdf.dataBase64,
				},
				{
					collectionKey,
					tags: opts.tags,
					includePdf: true,
				},
			);
			if (directRes.ok) {
				result = directRes;
			} else {
				// Graceful fallback for older backends that don't mount standalone `/api/add/file`:
				// reuse the already-fetched PDF bytes with the legacy `savePage` + `attachPdfBytes` path.
				prefetchedPdfPromise = Promise.resolve(fetchedPdf);
			}
		} else {
			prefetchedPdfPromise = Promise.resolve(fetchedPdf);
		}
	}

	if (!result) {
		// Speculatively prefetch browser-session PDF bytes in parallel with the metadata save so a
		// Cloudflare/paywall fallback uploads immediately without waiting for a second network RTT.
		if (!prefetchedPdfPromise) {
			prefetchedPdfPromise =
				directPagePdfUrl && typeof transport.attachPdfBytes === "function"
					? fetchPdfBytesForTab(tab.id, directPagePdfUrl).catch((err) => ({
						ok: false as const,
						error: describeError(err),
					}))
					: null;
		}
		result = await transport.savePage(settings, page, {
			collectionKey,
			tags: opts.tags,
			includePdf: wantsPdf,
		});
	}

	if (result.ok) {
		let finalResult: SaveOk = result;
		let toastDetail = result.title;
		let translatorPdfUrl: string | undefined;

		const isSparseWebpage =
			!result.duplicate &&
			!page.isPdf &&
			(!result.itemType || result.itemType === "webpage");

		if (isSparseWebpage && settings.autoDownloadTranslators) {
			try {
				const targetUrl = page.canonicalUrl || page.url;
				const cached = await translatorManager.resolveForUrl(targetUrl, {
					allowDownload: true,
				});
				if (cached) {
					const execResult = await translatorManager.executeIfAvailable({
						url: targetUrl,
						title: page.title,
						html: page.html,
						translator: cached,
					});
					const extractedItems =
						execResult?.ok && Array.isArray(execResult.items) ? execResult.items : [];
					const primaryItem = extractedItems[0];
					const detectedType =
						typeof execResult?.detectedType === "string" &&
							execResult.detectedType.trim().length > 0
							? execResult.detectedType.trim()
							: undefined;
					const executed = Boolean(
						execResult?.ok && (extractedItems.length > 0 || Boolean(detectedType)),
					);
					const extractedTitle =
						typeof primaryItem?.title === "string" && primaryItem.title.trim().length > 0
							? primaryItem.title.trim()
							: undefined;
					const extractedItemType =
						typeof primaryItem?.itemType === "string" &&
							primaryItem.itemType.trim().length > 0 &&
							primaryItem.itemType.trim() !== "webpage"
							? primaryItem.itemType.trim()
							: undefined;
					const targetRuntime: MatchedTranslatorSummary["targetRuntime"] = executed
						? "wasm"
						: result.mode === "desktop" || result.mode === "native"
							? result.mode
							: "desktop";
					const matchedTranslator: MatchedTranslatorSummary = {
						id: cached.header.translatorID,
						label: cached.header.label,
						cached: true,
						executed,
						targetRuntime,
						...(detectedType ? { detectedType } : {}),
						...(primaryItem ? { extractedItem: primaryItem } : {}),
					};
					finalResult = {
						...result,
						...(extractedTitle ? { title: extractedTitle } : {}),
						...(extractedItemType ? { itemType: extractedItemType } : {}),
						matchedTranslator,
					};
					translatorPdfUrl = pdfUrlFromTranslatorItem(primaryItem);
					if (executed) {
						toastDetail = `${finalResult.title} · Translator: ${cached.header.label}`;
					} else if (result.mode === "desktop") {
						toastDetail = `${finalResult.title} · Cached translator "${cached.header.label}" (ready for Zinc Desktop)`;
					} else if (result.mode === "native") {
						toastDetail = `${finalResult.title} · Cached translator "${cached.header.label}" (ready for Native Host)`;
					} else {
						toastDetail = `${finalResult.title} · Cached translator "${cached.header.label}" (ready for Zinc Desktop / Native Host)`;
					}
				}
			} catch {
				// On-demand translator fetch errors never fail an already-succeeded page save.
			}
		}

		// Browser-session PDF fallback: Desktop could not (or did not) download the PDF itself.
		let existingMatch: ExistingItemLike | null = null;
		let attachedPdfKey: string | undefined;
		if ((opts.includePdf ?? settings.autoAttachPdf) && !finalResult.pdfAttached) {
			const pdfUrl =
				page.pdfUrl ||
				finalResult.pdfUrl ||
				translatorPdfUrl ||
				(page.isPdf ? page.url : undefined);
			if (pdfUrl && typeof transport.attachPdfBytes === "function") {
				let needsPdf = !finalResult.duplicate;
				if (finalResult.duplicate) {
					const detection = tab.id !== undefined ? tabDetections.get(tab.id) : undefined;
					existingMatch = await lookupExistingItem(
						settings,
						existingQueryFor(page.url, detection?.url === tab.url ? detection : undefined),
					);
					needsPdf =
						existingMatch !== null &&
						existingMatch.key === finalResult.key &&
						!existingMatch.pdfAttachment;
				}
				if (needsPdf) {
					const attached =
						prefetchedPdfPromise && pdfUrl === directPagePdfUrl
							? await attachPrefetchedPdf(settings, finalResult.key, prefetchedPdfPromise)
							: await fetchAndAttachPdfForTab(settings, tab.id, finalResult.key, pdfUrl);
					if (attached.ok) {
						attachedPdfKey = attached.attachmentKey;
						const { pdfError: _dropped, ...rest } = finalResult;
						const attachmentFields = {
							pdfUrl,
							pdfAttached: true,
							pdfAttachmentKey: attached.attachmentKey,
						};
						finalResult = { ...rest, ...attachmentFields };
					} else {
						// The browser-session attempt ran last, so its error is the accurate one.
						finalResult = { ...finalResult, pdfError: attached.error };
					}
				}
			}
		}
		const savedPdfKey = attachedPdfKey ?? pdfAttachmentKeyOf(finalResult);
		const pdfNote = finalResult.pdfError
			? ` · PDF not attached: ${finalResult.pdfError}`
			: finalResult.pdfAttached
				? " · PDF attached"
				: "";

		await recordRecentSave({
			key: finalResult.key,
			title: finalResult.title,
			...(finalResult.itemType ? { itemType: finalResult.itemType } : {}),
			url: page.canonicalUrl || page.url,
			collectionKey: collectionKey || undefined,
			mode: finalResult.mode,
			duplicate: finalResult.duplicate,
			savedAt: Date.now(),
		});
		if (tab.id !== undefined && finalResult.itemType) {
			const refined: TabPageDetection = {
				url: tab.url,
				itemType: finalResult.itemType,
				iconKey: iconKeyForItemType(finalResult.itemType),
				label: labelForItemType(finalResult.itemType),
				isPdf: Boolean(page.isPdf),
				hasPdf: Boolean(page.isPdf || page.pdfUrl || finalResult.pdfAttached),
			};
			const previous = tabDetections.get(tab.id);
			if (previous?.url === tab.url) {
				for (const field of ["canonicalUrl", "doi", "pmid", "arxivId"] as const) {
					if (previous[field]) refined[field] = previous[field];
				}
			}
			tabDetections.set(tab.id, refined);
			updateTabActionAppearance(tab.id, refined);
		}
		if (tab.id !== undefined) {
			const matched =
				existingMatch !== null && existingMatch.key === finalResult.key ? existingMatch : null;
			const priorPdf = matched?.pdfAttachment;
			applyExistingState(tab.id, {
				key: finalResult.key,
				title: finalResult.title,
				itemType: finalResult.itemType ?? matched?.itemType ?? "webpage",
				collections: matched ? matched.collections : [],
				...(savedPdfKey
					? {
						pdfAttachment: {
							key: savedPdfKey,
							title: "PDF",
							contentType: "application/pdf",
							hasFile: true,
						},
					}
					: priorPdf
						? { pdfAttachment: priorPdf }
						: {}),
			});
		}
		flashBadge(true, tab.id);
		await toast(tab.id, settings, {
			status: finalResult.duplicate ? "duplicate" : "success",
			title: finalResult.duplicate ? "Already in Zinc" : "Saved to Zinc",
			detail: finalResult.duplicate ? toastDetail : toastDetail + pdfNote,
		});
		return finalResult;
	} else {
		flashBadge(false, tab.id);
		await toast(tab.id, settings, {
			status: "error",
			title: "Could not save to Zinc",
			detail: result.error,
		});
	}

	return result;
}

async function handleSaveIdentifier(opts: {
	identifier: string;
	collectionKey?: string;
	tags?: string[];
	tabId?: number;
	/** The open popup shows its own result, so no in-page toast is sent. */
	fromPopup?: boolean;
}): Promise<SaveResult> {
	const settings = await loadSettings();
	const toast: typeof sendTabToast = opts.fromPopup === true ? async () => { } : sendTabToast;
	const collectionKey =
		opts.collectionKey !== undefined ? opts.collectionKey : settings.defaultCollectionKey;

	const result =
		typeof transport.saveIdentifierWithBrowserFallback === "function"
			? await transport.saveIdentifierWithBrowserFallback(settings, opts.identifier, {
					collectionKey,
					tags: opts.tags,
				})
			: await transport.saveIdentifier(settings, opts.identifier, {
					collectionKey,
					tags: opts.tags,
				});

	if (result.ok) {
		await recordRecentSave({
			key: result.key,
			title: result.title,
			...(result.itemType ? { itemType: result.itemType } : {}),
			identifier: opts.identifier.trim(),
			collectionKey: collectionKey || undefined,
			mode: result.mode,
			duplicate: result.duplicate,
			savedAt: Date.now(),
		});
		flashBadge(true, opts.tabId);
		await toast(opts.tabId, settings, {
			status: result.duplicate ? "duplicate" : "success",
			title: result.duplicate ? "Already in Zinc" : "Saved to Zinc",
			detail: result.title,
		});
	} else {
		flashBadge(false, opts.tabId);
		await toast(opts.tabId, settings, {
			status: "error",
			title: "Could not save identifier",
			detail: result.error,
		});
	}

	return result;
}

// ---------------------------------------------------------------------------
// Multi-item search-result picker
// ---------------------------------------------------------------------------

const CANDIDATE_FIELDS = [
	"authors",
	"venue",
	"year",
	"url",
	"identifier",
	"pdfUrl",
	"itemType",
] as const;

/** Keep only well-formed candidates from an untrusted message payload. */
function sanitizeCandidates(raw: unknown): SearchResultCandidate[] {
	if (!Array.isArray(raw)) return [];
	const out: SearchResultCandidate[] = [];
	for (const entry of raw.slice(0, MAX_SEARCH_RESULTS)) {
		if (!entry || typeof entry !== "object") continue;
		const e = entry as Record<string, unknown>;
		if (typeof e.title !== "string" || e.title.trim().length === 0) continue;
		const item: SearchResultCandidate = {
			id: typeof e.id === "string" && e.id ? e.id : `r${out.length + 1}`,
			title: e.title.trim(),
		};
		for (const field of CANDIDATE_FIELDS) {
			const value = e[field];
			if (typeof value === "string" && value.trim().length > 0) item[field] = value.trim();
		}
		out.push(item);
	}
	return out;
}

async function handleGetSearchResults(tabId?: number): Promise<GetSearchResultsResponse> {
	const tab = await resolveTab(tabId);
	const effectiveUrl = tab?.url || (tab?.id !== undefined ? tabDetections.get(tab.id)?.url : undefined);
	if (!tab || tab.id === undefined || !isCapturableUrl(effectiveUrl)) {
		return { ok: false, error: "Open a search results page to pick items." };
	}
	// A page whose content script or detect.js is already running answers even if injection is refused.
	await ensureContentScript(tab.id);
	try {
		const res = (await globalThis.chrome?.tabs?.sendMessage(tab.id, {
			type: "zinc:extractSearchResults",
		})) as { ok?: boolean; items?: unknown; error?: string } | undefined;
		if (res?.ok && Array.isArray(res.items)) {
			return { ok: true, items: sanitizeCandidates(res.items) };
		}
		return { ok: false, error: res?.error || "Could not read the results on this page." };
	} catch (err) {
		return { ok: false, error: describeError(err) };
	}
}

function existingQueryForCandidate(item: SearchResultCandidate): ExistingItemQuery {
	const id = item.identifier ?? "";
	const pmid = id.match(/^PMID:(\d+)$/i)?.[1];
	const arxiv = id.match(/^arXiv:(.+)$/i)?.[1];
	const doi = /^10\.\d{4,9}\//.test(id) ? id : undefined;
	return {
		...(item.url ? { url: item.url } : {}),
		...(pmid ? { pmid } : {}),
		...(arxiv ? { arxiv } : {}),
		...(doi ? { doi } : {}),
	};
}

type BatchItemResult = Extract<BatchSaveResponse, { ok: true }>["results"][number];

async function saveBatchItem(
	settings: ExtensionSettings,
	tabId: number | undefined,
	item: SearchResultCandidate,
	opts: { collectionKey: string; tags?: string[]; includePdf: boolean },
): Promise<BatchItemResult> {
	const { collectionKey, tags, includePdf } = opts;
	try {
		let res: SaveResult;
		let pdfUrl = item.pdfUrl;
		if (item.identifier) {
			res = await transport.saveIdentifier(settings, item.identifier, { collectionKey, tags });
		} else if (item.url) {
			const isPdf = looksLikePdfUrl(item.url);
			res = await transport.savePage(
				settings,
				{
					url: item.url,
					title: item.title,
					isPdf,
					...(item.pdfUrl ? { pdfUrl: item.pdfUrl } : {}),
				},
				{ collectionKey, tags, includePdf },
			);
			if (res.ok) pdfUrl = item.pdfUrl || res.pdfUrl || (isPdf ? item.url : undefined);
		} else {
			return {
				id: item.id,
				title: item.title,
				ok: false,
				error: "This result has no identifier or link to save.",
			};
		}
		if (!res.ok) return { id: item.id, title: item.title, ok: false, error: res.error };

		let pdfAttached = res.pdfAttached === true;
		if (includePdf && pdfUrl && !pdfAttached) {
			// An item already in the library only gets a PDF when it has none yet.
			let needsPdf = true;
			if (res.duplicate) {
				const match = await lookupExistingItem(settings, existingQueryForCandidate(item));
				needsPdf = match !== null && match.key === res.key && !match.pdfAttachment;
			}
			if (needsPdf) {
				pdfAttached = (await fetchAndAttachPdfForTab(settings, tabId, res.key, pdfUrl)).ok;
			}
		}

		await recordRecentSave({
			key: res.key,
			title: res.title || item.title,
			...((res.itemType ?? item.itemType) ? { itemType: res.itemType ?? item.itemType } : {}),
			...(item.url ? { url: item.url } : {}),
			...(item.identifier ? { identifier: item.identifier } : {}),
			collectionKey: collectionKey || undefined,
			mode: res.mode,
			duplicate: res.duplicate,
			savedAt: Date.now(),
		});
		return {
			id: item.id,
			title: res.title || item.title,
			ok: true,
			key: res.key,
			...(res.duplicate ? { duplicate: true } : {}),
			...(pdfAttached ? { pdfAttached: true } : {}),
		};
	} catch (err) {
		return { id: item.id, title: item.title, ok: false, error: describeError(err) };
	}
}

function pluralItems(count: number): string {
	return `${count} ${count === 1 ? "item" : "items"}`;
}

async function handleSaveBatchItems(opts: {
	tabId?: number;
	items: SearchResultCandidate[];
	collectionKey?: string;
	tags?: string[];
	includePdf?: boolean;
	/** The open popup shows its own result, so no in-page toast is sent. */
	fromPopup?: boolean;
}): Promise<BatchSaveResponse> {
	if (opts.items.length === 0) return { ok: false, error: "Select at least one item to save." };

	const settings = await loadSettings();
	const tab = await resolveTab(opts.tabId);
	const toast: typeof sendTabToast = opts.fromPopup === true ? async () => { } : sendTabToast;
	const collectionKey =
		opts.collectionKey !== undefined ? opts.collectionKey : settings.defaultCollectionKey;
	const includePdf = opts.includePdf ?? settings.autoAttachPdf;

	await toast(tab?.id, settings, {
		status: "saving",
		title: `Saving ${pluralItems(opts.items.length)} to Zinc…`,
	});

	// One at a time: parallel saves contend for the library's SQLite writer.
	const results: BatchItemResult[] = [];
	for (const item of opts.items) {
		results.push(
			await saveBatchItem(settings, tab?.id, item, {
				collectionKey,
				tags: opts.tags,
				includePdf,
			}),
		);
	}

	const duplicates = results.filter((r) => r.ok && r.duplicate).length;
	const saved = results.filter((r) => r.ok && !r.duplicate).length;
	const failed = results.filter((r) => !r.ok).length;
	const pdfsAttached = results.filter((r) => r.pdfAttached).length;

	flashBadge(saved + duplicates > 0, tab?.id);
	const detail = [
		duplicates > 0 ? `${duplicates} already in library` : "",
		pdfsAttached > 0 ? `${pdfsAttached} ${pdfsAttached === 1 ? "PDF" : "PDFs"} attached` : "",
		failed > 0 ? `${failed} failed` : "",
	]
		.filter(Boolean)
		.join(" · ");
	await toast(tab?.id, settings, {
		status: saved + duplicates === 0 ? "error" : saved === 0 ? "duplicate" : "success",
		title:
			saved + duplicates === 0
				? "Could not save to Zinc"
				: saved === 0
					? "Already in Zinc"
					: `Saved ${pluralItems(saved)} to Zinc`,
		...(detail ? { detail } : {}),
	});

	return { ok: true, saved, duplicates, failed, pdfsAttached, results };
}

function libraryUrlWithItemHash(
	currentUrl: string | undefined,
	baseLibraryUrl: string,
	expectedBrowserMode: boolean,
	itemKey: string,
	attachmentKey?: string,
): string {
	const hashParams = new URLSearchParams({ item: itemKey });
	if (attachmentKey) {
		hashParams.set("attachment", attachmentKey);
	}
	const hash = `#${hashParams.toString()}`;
	if (currentUrl) {
		try {
			const parsed = new URL(currentUrl);
			parsed.hash = hash;
			return parsed.toString();
		} catch {
			const withoutHash = currentUrl.split("#")[0] ?? currentUrl;
			return `${withoutHash}${hash}`;
		}
	}
	const fallbackBase = expectedBrowserMode ? `${baseLibraryUrl}?mode=browser` : baseLibraryUrl;
	return `${fallbackBase}${hash}`;
}

async function handleOpenLibrary(
	itemKey?: string,
	attachmentKey?: string,
): Promise<{ ok: true; tabId?: number } | { ok: false; error: string }> {
	const runtime = globalThis.chrome?.runtime;
	const tabs = globalThis.chrome?.tabs;
	if (!runtime || !tabs) {
		return { ok: false, error: "Tabs API is unavailable" };
	}

	const trimmedKey =
		typeof itemKey === "string" && itemKey.trim().length > 0 ? itemKey.trim() : undefined;
	const trimmedAtt =
		typeof attachmentKey === "string" && attachmentKey.trim().length > 0
			? attachmentKey.trim()
			: undefined;
	const settings = await loadSettings();
	const baseLibraryUrl = runtime.getURL(LIBRARY_PAGE_PATH);
	const expectedBrowserMode = settings.mode === "browser";
	const params = new URLSearchParams();
	if (expectedBrowserMode) {
		params.set("mode", "browser");
	}
	if (trimmedKey) {
		params.set("item", trimmedKey);
		if (trimmedAtt) {
			params.set("attachment", trimmedAtt);
		}
	}
	const targetUrl = params.toString() ? `${baseLibraryUrl}?${params.toString()}` : baseLibraryUrl;

	const existing = await tabs.query({ url: `${baseLibraryUrl}*` });
	const first = existing[0];
	if (first?.id !== undefined) {
		let modeMismatch = false;
		if (first.url) {
			try {
				const parsed = new URL(first.url);
				modeMismatch = (parsed.searchParams.get("mode") === "browser") !== expectedBrowserMode;
			} catch {
				modeMismatch = first.url !== targetUrl;
			}
		}

		if (modeMismatch) {
			await tabs.update(first.id, { active: true, url: targetUrl });
			if (first.windowId !== undefined) {
				await globalThis.chrome?.windows?.update(first.windowId, { focused: true });
			}
			return { ok: true, tabId: first.id };
		}

		await tabs.update(first.id, { active: true });
		if (first.windowId !== undefined) {
			await globalThis.chrome?.windows?.update(first.windowId, { focused: true });
		}

		if (trimmedKey) {
			let delivered = false;
			if (typeof tabs.sendMessage === "function") {
				try {
					const reply = (await tabs.sendMessage(first.id, {
						type: "zinc:revealInWeb",
						itemKey: trimmedKey,
						...(trimmedAtt ? { attachmentKey: trimmedAtt } : {}),
					})) as { ok?: boolean } | undefined;
					delivered = reply?.ok !== false;
				} catch {
					delivered = false;
				}
			}
			if (!delivered) {
				const hashUrl = libraryUrlWithItemHash(
					first.url,
					baseLibraryUrl,
					expectedBrowserMode,
					trimmedKey,
					trimmedAtt,
				);
				await tabs.update(first.id, { url: hashUrl, active: true });
			}
		}

		return { ok: true, tabId: first.id };
	}

	const created = await tabs.create({ url: targetUrl, active: true });
	return { ok: true, tabId: created.id };
}

/** Open an attachment in Zinc's built-in Web Reader tab (`library/reader/index.html`). */
async function handleOpenPdf(
	_itemKey: string,
	attachmentKey: string,
): Promise<{ ok: true } | { ok: false; error: string }> {
	const key = attachmentKey.trim();
	if (!key) {
		return { ok: false, error: "No attachment key was provided" };
	}
	const runtime = globalThis.chrome?.runtime;
	const tabs = globalThis.chrome?.tabs;
	if (!runtime?.getURL || !tabs) {
		return { ok: false, error: "Tabs API is unavailable" };
	}
	const settings = await loadSettings();
	const params = new URLSearchParams({ attachment: key });
	if (settings.mode === "browser") {
		params.set("mode", "browser");
	} else if (settings.nativeHostName && settings.nativeHostName !== DEFAULT_SETTINGS.nativeHostName) {
		params.set("host", settings.nativeHostName);
	}
	const readerUrl = `${runtime.getURL("library/reader/index.html")}?${params.toString()}`;
	try {
		await tabs.create({ url: readerUrl, active: true });
		return { ok: true };
	} catch (err) {
		return { ok: false, error: describeError(err) };
	}
}

async function handleRevealItem(
	itemKey: string,
	attachmentKey?: string,
): Promise<{ ok: true } | { ok: false; error: string }> {
	if (typeof transport.revealItem !== "function") {
		return { ok: false, error: "This Zinc connection cannot open items yet" };
	}
	const settings = await loadSettings();
	const revealed = await transport.revealItem(settings, itemKey, attachmentKey);
	if (!revealed.ok) return revealed;
	if (revealed.openLibrary) {
		const library = await handleOpenLibrary(itemKey, attachmentKey);
		if (!library.ok) return library;
	}
	return { ok: true };
}

/** Attach the PDF behind the current tab to an item that is already in the library. */
async function handleAttachPdfToExisting(
	tabId: number | undefined,
	itemKey: string,
): Promise<
	{ ok: true; pdfAttachmentKey: string; title?: string; itemType?: string } | { ok: false; error: string }
> {
	const settings = await loadSettings();
	const tab = await resolveTab(tabId);
	if (!tab || !isCapturableUrl(tab.url)) {
		return { ok: false, error: "Cannot attach a PDF from browser internal or empty pages." };
	}
	const { page, probedPdf } = await captureTabSnapshotWithProbe(tab);
	const pdfUrl = page.pdfUrl || (page.isPdf ? page.url : undefined);
	if (!pdfUrl) return { ok: false, error: "No PDF was found on this page." };

	const attached = probedPdf
		? await attachPrefetchedPdf(
				settings,
				itemKey,
				Promise.resolve({
					ok: true as const,
					dataBase64: probedPdf.dataBase64,
					filename: probedPdf.filename,
				}),
			)
		: await fetchAndAttachPdfForTab(settings, tab.id, itemKey, pdfUrl);
	if (!attached.ok) return attached;

	let upgraded: { title: string; itemType: string } | null = null;
	const cached = tab.id !== undefined ? tabDetections.get(tab.id)?.existingItem : undefined;
	if (
		typeof transport.enrichSparseParentFromPdf === "function" &&
		(!cached || cached.key !== itemKey || cached.itemType === "webpage" || cached.itemType === "document")
	) {
		upgraded = await transport.enrichSparseParentFromPdf(
			settings,
			itemKey,
			attached.attachmentKey,
			pdfUrl,
			probedPdf?.dataBase64,
		);
	}

	if (tab.id !== undefined && cached && cached.key === itemKey) {
		applyExistingState(tab.id, {
			...cached,
			...(upgraded ? { title: upgraded.title, itemType: upgraded.itemType } : {}),
			pdfAttachment: {
				key: attached.attachmentKey,
				title: "PDF",
				contentType: "application/pdf",
				hasFile: true,
			},
		});
	}
	return {
		ok: true,
		pdfAttachmentKey: attached.attachmentKey,
		...(upgraded ? { title: upgraded.title, itemType: upgraded.itemType } : {}),
	};
}

async function handleRetrieveMetadata(
	attachmentKeys: string[],
	parentKey?: string,
): Promise<{
	ok: boolean;
	found: number;
	failed: number;
	parentKey?: string;
	title?: string;
	itemType?: string;
	error?: string;
}> {
	const cleaned = attachmentKeys
		.map((k) => (typeof k === "string" ? k.trim() : ""))
		.filter(Boolean);
	if (cleaned.length === 0) {
		return { ok: false, found: 0, failed: 0, error: "No PDF attachments selected." };
	}
	const settings = await loadSettings();
	const trimmedParent = typeof parentKey === "string" ? parentKey.trim() : "";
	if (trimmedParent && typeof transport.retrieveMetadataForParentFromPdf === "function") {
		return transport.retrieveMetadataForParentFromPdf(settings, trimmedParent, cleaned[0]!);
	}
	if (typeof transport.retrieveMetadataForAttachments !== "function") {
		return {
			ok: false,
			found: 0,
			failed: cleaned.length,
			error: "Metadata retrieval is unavailable.",
		};
	}
	return transport.retrieveMetadataForAttachments(settings, cleaned);
}

// ---------------------------------------------------------------------------
// CONTRACT.md Offscreen Storage Proxy
// ---------------------------------------------------------------------------

function isOffscreenSender(sender: ChromeMessageSender): boolean {
	const runtime = globalThis.chrome?.runtime;
	if (!runtime || sender.id !== runtime.id) return false;
	const url = sender.url || "";
	const expectedBase = runtime.getURL(OFFSCREEN_PATH);
	if (
		url === expectedBase ||
		url.startsWith(`${expectedBase}?`) ||
		url.startsWith(`${expectedBase}#`)
	) {
		return true;
	}
	return /^(?:chrome|moz)-extension:\/\/[^/]+\/library\/offscreen\.html(\?|#|$)/.test(url);
}

async function handleStorageProxy(
	payload: { op?: unknown; name?: unknown; value?: unknown },
	sender: ChromeMessageSender,
): Promise<{ ok: true; value?: unknown } | { ok: false; error: string }> {
	const op = payload.op;
	const name = typeof payload.name === "string" ? payload.name : "";

	if (
		!isOffscreenSender(sender) ||
		!STORAGE_ALLOWED_KEYS.has(name) ||
		(op !== "get" && op !== "set" && op !== "remove") ||
		(op !== "get" && !STORAGE_WRITABLE_KEYS.has(name))
	) {
		return { ok: false, error: "refused" };
	}

	const storage = globalThis.chrome?.storage?.local;
	if (!storage) {
		return { ok: false, error: "storage unavailable" };
	}

	if (op === "get") {
		const record = await storage.get(name);
		return { ok: true, value: record[name] };
	}
	if (op === "set") {
		await storage.set({ [name]: payload.value });
		return { ok: true };
	}
	await storage.remove(name);
	return { ok: true };
}

// ---------------------------------------------------------------------------
// Context Menus
// ---------------------------------------------------------------------------

function registerContextMenus(): void {
	const menus = globalThis.chrome?.contextMenus;
	if (!menus) return;
	menus.removeAll(() => {
		menus.create({
			id: MENU_SAVE_PAGE,
			title: "Save Page to Zinc",
			contexts: ["page", "frame"],
		});
		menus.create({
			id: MENU_SAVE_LINK,
			title: "Save Link to Zinc",
			contexts: ["link"],
		});
		menus.create({
			id: MENU_SAVE_SELECTION,
			title: "Save Selection / DOI to Zinc",
			contexts: ["selection"],
		});
	});
}

async function handleContextMenuClick(
	info: ChromeContextMenuInfo,
	tab?: ChromeTab,
): Promise<void> {
	const settings = await loadSettings();

	if (info.menuItemId === MENU_SAVE_PAGE) {
		await handleSaveCurrentTab({ tabId: tab?.id });
		return;
	}

	if (info.menuItemId === MENU_SAVE_LINK && isCapturableUrl(info.linkUrl)) {
		const linkUrl = info.linkUrl;
		if (tab?.id !== undefined) {
			await ensureContentScript(tab.id);
			await sendTabToast(tab.id, settings, {
				status: "saving",
				title: "Saving link to Zinc…",
				detail: linkUrl,
			});
		}

		const page: CapturedPage = {
			url: linkUrl,
			title: linkUrl,
			isPdf: looksLikePdfUrl(linkUrl),
			...(looksLikePdfUrl(linkUrl) ? { pdfUrl: linkUrl } : {}),
		};
		const result = await transport.savePage(settings, page, {
			collectionKey: settings.defaultCollectionKey,
			includePdf: settings.autoAttachPdf,
		});

		if (result.ok) {
			await recordRecentSave({
				key: result.key,
				title: result.title,
				...(result.itemType ? { itemType: result.itemType } : {}),
				url: linkUrl,
				collectionKey: settings.defaultCollectionKey || undefined,
				mode: result.mode,
				duplicate: result.duplicate,
				savedAt: Date.now(),
			});
			flashBadge(true, tab?.id);
			await sendTabToast(tab?.id, settings, {
				status: result.duplicate ? "duplicate" : "success",
				title: result.duplicate ? "Already in Zinc" : "Saved to Zinc",
				detail: result.title,
			});
		} else {
			flashBadge(false, tab?.id);
			await sendTabToast(tab?.id, settings, {
				status: "error",
				title: "Could not save link",
				detail: result.error,
			});
		}
		return;
	}

	if (info.menuItemId === MENU_SAVE_SELECTION) {
		const text = (info.selectionText || "").trim();
		if (!text) return;
		if (tab?.id !== undefined) {
			await ensureContentScript(tab.id);
		}
		if (/^https?:\/\/\S+$/i.test(text)) {
			const page: CapturedPage = {
				url: text,
				title: text,
				isPdf: looksLikePdfUrl(text),
				...(looksLikePdfUrl(text) ? { pdfUrl: text } : {}),
			};
			const result = await transport.savePage(settings, page, {
				collectionKey: settings.defaultCollectionKey,
				includePdf: settings.autoAttachPdf,
			});
			if (result.ok) {
				await recordRecentSave({
					key: result.key,
					title: result.title,
					...(result.itemType ? { itemType: result.itemType } : {}),
					url: text,
					collectionKey: settings.defaultCollectionKey || undefined,
					mode: result.mode,
					duplicate: result.duplicate,
					savedAt: Date.now(),
				});
				flashBadge(true, tab?.id);
				await sendTabToast(tab?.id, settings, {
					status: result.duplicate ? "duplicate" : "success",
					title: result.duplicate ? "Already in Zinc" : "Saved to Zinc",
					detail: result.title,
				});
			} else {
				flashBadge(false, tab?.id);
				await sendTabToast(tab?.id, settings, {
					status: "error",
					title: "Could not save selection",
					detail: result.error,
				});
			}
			return;
		}

		await handleSaveIdentifier({
			identifier: text,
			tabId: tab?.id,
		});
	}
}

// ---------------------------------------------------------------------------
// Service Worker Event Wiring
// ---------------------------------------------------------------------------

export function installBackgroundListeners(): void {
	const api = globalThis.chrome;
	if (!api?.runtime) return;

	api.runtime.onInstalled?.addListener(() => {
		registerContextMenus();
	});

	api.contextMenus?.onClicked.addListener((info, tab) => {
		void handleContextMenuClick(info, tab);
	});

	api.tabs?.onRemoved?.addListener((tabId) => {
		tabDetections.delete(tabId);
	});

	api.tabs?.onUpdated?.addListener((tabId, changeInfo) => {
		if (typeof changeInfo.url === "string" && tabDetections.get(tabId)?.url !== changeInfo.url) {
			// Navigated away: the cached detection and library match describe the old page.
			tabDetections.delete(tabId);
		}
		if (typeof changeInfo.url === "string" && !isCapturableUrl(changeInfo.url)) {
			resetTabActionAppearance(tabId);
		}
	});

	api.runtime.onMessage.addListener((raw, sender, sendResponse) => {
		if (!raw || typeof raw !== "object") return false;
		const msg = raw as Record<string, unknown>;

		// Only accept messages originating from this extension.
		if (sender.id && sender.id !== api.runtime.id) {
			return false;
		}

		// CONTRACT.md: { zincEnsureDb: true }
		if (msg.zincEnsureDb === true) {
			ensureOffscreenDocument().then(
				() => sendResponse({ ok: true }),
				(err) =>
					sendResponse({
						ok: false,
						error: err instanceof Error ? err.message : String(err),
					}),
			);
			return true;
		}

		// CONTRACT.md: { zincStorage: { op, name, value } }
		if (msg.zincStorage && typeof msg.zincStorage === "object") {
			handleStorageProxy(
				msg.zincStorage as { op?: unknown; name?: unknown; value?: unknown },
				sender,
			).then(
				(reply) => sendResponse(reply),
				(err) =>
					sendResponse({
						ok: false,
						error: err instanceof Error ? err.message : String(err),
					}),
			);
			return true;
		}

		// Popup & Options RPC messages
		switch (msg.type) {
			case "zinc:pageDetected": {
				const tabId = sender.tab?.id;
				const url = typeof msg.url === "string" ? msg.url : sender.tab?.url || "";
				if (tabId !== undefined && isCapturableUrl(url)) {
					const itemType =
						typeof msg.itemType === "string" && msg.itemType.trim().length > 0
							? msg.itemType.trim()
							: "webpage";
					const detection: TabPageDetection = {
						url,
						itemType,
						iconKey: iconKeyForItemType(itemType),
						label:
							typeof msg.label === "string" && msg.label.trim().length > 0
								? msg.label.trim()
								: labelForItemType(itemType),
						isPdf: msg.isPdf === true,
						hasPdf: msg.hasPdf === true || msg.isPdf === true,
					};
					for (const [field, value] of [
						["canonicalUrl", msg.canonicalUrl],
						["doi", msg.doi],
						["pmid", msg.pmid],
						["arxivId", msg.arxivId],
					] as const) {
						if (typeof value === "string" && value.trim().length > 0) {
							detection[field] = value.trim();
						}
					}
					// Keep the known library match for this URL until the fresh lookup lands.
					const previous = tabDetections.get(tabId);
					if (previous?.url === url && previous.existingItem) {
						detection.existingItem = previous.existingItem;
					}
					tabDetections.set(tabId, detection);
					updateTabActionAppearance(tabId, detection);
					refreshExistingForTab(tabId, url).catch(() => {
						// A failed library lookup leaves the tab without an in-library badge.
					});
					sendResponse({ ok: true, iconKey: detection.iconKey });
				} else {
					sendResponse({ ok: false });
				}
				return false;
			}
			case "zinc:getState": {
				const tabId = typeof msg.tabId === "number" ? msg.tabId : undefined;
				handleGetState(tabId).then(
					(state) => sendResponse(state),
					(err) =>
						sendResponse({
							ok: false,
							error: err instanceof Error ? err.message : String(err),
						}),
				);
				return true;
			}
			case "zinc:saveCurrentTab": {
				handleSaveCurrentTab({
					tabId: typeof msg.tabId === "number" ? msg.tabId : undefined,
					collectionKey:
						typeof msg.collectionKey === "string" ? msg.collectionKey : undefined,
					tags: Array.isArray(msg.tags)
						? msg.tags.map((t) => String(t))
						: undefined,
					includePdf:
						typeof msg.includePdf === "boolean" ? msg.includePdf : undefined,
					fromPopup: msg.fromPopup === true,
				}).then(
					(res) => sendResponse(res),
					(err) =>
						sendResponse({
							ok: false,
							error: err instanceof Error ? err.message : String(err),
						}),
				);
				return true;
			}
			case "zinc:saveIdentifier": {
				handleSaveIdentifier({
					identifier: typeof msg.identifier === "string" ? msg.identifier : "",
					fromPopup: msg.fromPopup === true,
					tabId: typeof msg.tabId === "number" ? msg.tabId : undefined,
					collectionKey:
						typeof msg.collectionKey === "string" ? msg.collectionKey : undefined,
					tags: Array.isArray(msg.tags)
						? msg.tags.map((t) => String(t))
						: undefined,
				}).then(
					(res) => sendResponse(res),
					(err) =>
						sendResponse({
							ok: false,
							error: err instanceof Error ? err.message : String(err),
						}),
				);
				return true;
			}
			case "zinc:getSearchResults": {
				handleGetSearchResults(typeof msg.tabId === "number" ? msg.tabId : undefined).then(
					(res) => sendResponse(res),
					(err) => sendResponse({ ok: false, error: describeError(err) }),
				);
				return true;
			}
			case "zinc:saveBatchItems": {
				handleSaveBatchItems({
					tabId: typeof msg.tabId === "number" ? msg.tabId : undefined,
					items: sanitizeCandidates(msg.items),
					collectionKey:
						typeof msg.collectionKey === "string" ? msg.collectionKey : undefined,
					tags: Array.isArray(msg.tags) ? msg.tags.map((t) => String(t)) : undefined,
					includePdf: typeof msg.includePdf === "boolean" ? msg.includePdf : undefined,
					fromPopup: msg.fromPopup === true,
				}).then(
					(res) => sendResponse(res),
					(err) => sendResponse({ ok: false, error: describeError(err) }),
				);
				return true;
			}
			case "zinc:openPdf": {
				handleOpenPdf(
					typeof msg.itemKey === "string" ? msg.itemKey : "",
					typeof msg.attachmentKey === "string" ? msg.attachmentKey : "",
				).then(
					(res) => sendResponse(res),
					(err) => sendResponse({ ok: false, error: describeError(err) }),
				);
				return true;
			}
			case "zinc:revealItem": {
				handleRevealItem(
					typeof msg.itemKey === "string" ? msg.itemKey : "",
					typeof msg.attachmentKey === "string" && msg.attachmentKey.trim()
						? msg.attachmentKey.trim()
						: undefined,
				).then(
					(res) => sendResponse(res),
					(err) => sendResponse({ ok: false, error: describeError(err) }),
				);
				return true;
			}
			case "zinc:attachPdfToExisting": {
				handleAttachPdfToExisting(
					typeof msg.tabId === "number" ? msg.tabId : undefined,
					typeof msg.itemKey === "string" ? msg.itemKey : "",
				).then(
					(res) => sendResponse(res),
					(err) => sendResponse({ ok: false, error: describeError(err) }),
				);
				return true;
			}
			case "zinc:retrieveMetadata": {
				const keys = Array.isArray(msg.attachmentKeys)
					? msg.attachmentKeys.filter((k): k is string => typeof k === "string")
					: [];
				const parentKey =
					typeof msg.parentKey === "string" && msg.parentKey.trim()
						? msg.parentKey.trim()
						: undefined;
				handleRetrieveMetadata(keys, parentKey).then(
					(res) => sendResponse(res),
					(err) =>
						sendResponse({
							ok: false,
							found: 0,
							failed: keys.length,
							error: describeError(err),
						}),
				);
				return true;
			}
			case "zinc:addByIdentifier": {
				const identifier = typeof msg.identifier === "string" ? msg.identifier : "";
				const collectionKey =
					typeof msg.collectionKey === "string" ? msg.collectionKey : undefined;
				handleSaveIdentifier({
					identifier,
					...(collectionKey !== undefined ? { collectionKey } : {}),
					fromPopup: true,
				}).then(
					(res) => sendResponse(res),
					(err) => sendResponse({ ok: false, error: describeError(err) }),
				);
				return true;
			}
			case "zinc:openLibrary": {
				const itemKey = typeof msg.itemKey === "string" ? msg.itemKey : undefined;
				const attachmentKey =
					typeof msg.attachmentKey === "string" && msg.attachmentKey.trim()
						? msg.attachmentKey.trim()
						: undefined;
				handleOpenLibrary(itemKey, attachmentKey).then(
					(res) => sendResponse(res),
					(err) =>
						sendResponse({
							ok: false,
							error: err instanceof Error ? err.message : String(err),
						}),
				);
				return true;
			}
			case "zinc:getSettings": {
				loadSettings().then(
					(settings) => sendResponse({ ok: true, settings }),
					(err) =>
						sendResponse({
							ok: false,
							error: err instanceof Error ? err.message : String(err),
						}),
				);
				return true;
			}
			case "zinc:saveSettings": {
				const patch =
					msg.settings && typeof msg.settings === "object"
						? (msg.settings as Partial<ExtensionSettings>)
						: {};
				saveSettings(patch).then(
					(settings) => sendResponse({ ok: true, settings }),
					(err) =>
						sendResponse({
							ok: false,
							error: err instanceof Error ? err.message : String(err),
						}),
				);
				return true;
			}
			case "zinc:getTranslatorStatus": {
				translatorManager.getStatus().then(
					(status) => sendResponse({ ok: true, status }),
					(err) =>
						sendResponse({
							ok: false,
							error: err instanceof Error ? err.message : String(err),
						}),
				);
				return true;
			}
			case "zinc:syncTranslators": {
				translatorManager
					.syncCatalog({
						force: typeof msg.force === "boolean" ? msg.force : true,
						downloadAll: typeof msg.downloadAll === "boolean" ? msg.downloadAll : false,
					})
					.then(
						(status) => sendResponse({ ok: true, status }),
						(err) =>
							sendResponse({
								ok: false,
								error: err instanceof Error ? err.message : String(err),
							}),
					);
				return true;
			}
			case "zinc:clearTranslatorCache": {
				translatorManager.clearCache().then(
					(status) => sendResponse({ ok: true, status }),
					(err) =>
						sendResponse({
							ok: false,
							error: err instanceof Error ? err.message : String(err),
						}),
				);
				return true;
			}
			case "zinc:pairDesktop": {
				loadSettings()
					.then((settings) => transport.pairWithDesktop(settings))
					.then(async (res) => {
						if (res.ok) {
							await saveSettings({ apiToken: res.token });
							sendResponse({ ok: true, source: res.source, paired: true });
						} else {
							sendResponse({ ok: false, error: res.error });
						}
					})
					.catch((err) =>
						sendResponse({
							ok: false,
							error: err instanceof Error ? err.message : String(err),
						}),
					);
				return true;
			}
			default:
				return false;
		}
	});
}

installBackgroundListeners();
