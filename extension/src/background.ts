// SPDX-License-Identifier: Apache-2.0

import { iconKeyForItemType, labelForItemType, type ItemIconKey } from "./detect.ts";
import { TranslatorManager } from "./translators.ts";
import { ZincTransport } from "./transport.ts";
import {
	DEFAULT_SETTINGS,
	MAX_RECENT_SAVES,
	STORAGE_KEY_RECENT_SAVES,
	STORAGE_KEY_SETTINGS,
	type ActiveTabSummary,
	type CapturedPage,
	type ChromeContextMenuInfo,
	type ChromeMessageSender,
	type ChromeTab,
	type ExtensionSettings,
	type MatchedTranslatorSummary,
	type PopupState,
	type RecentSave,
	type SaveResult,
	type SettingsMode,
	type ToastMessage,
} from "./types.ts";

const OFFSCREEN_PATH = "library/offscreen.html";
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
	const title = `Save to Zinc (${suffix})`;
	try {
		void action.setIcon?.({ tabId, path });
		void action.setTitle?.({ tabId, title });
	} catch {
		// Tab may already have closed.
	}
}

function resetTabActionAppearance(tabId: number): void {
	tabDetections.delete(tabId);
	const action = globalThis.chrome?.action;
	if (!action) return;
	try {
		void action.setIcon?.({ tabId, path: DEFAULT_ACTION_ICON_PATHS });
		void action.setTitle?.({ tabId, title: "Save to Zinc" });
	} catch {
		// Tab may already have closed.
	}
}

/** Returns true when the Chromium `chrome.offscreen` API is available in this browser. */
export function hasOffscreenApi(): boolean {
	const offscreen = globalThis.chrome?.offscreen;
	return Boolean(offscreen && typeof offscreen.createDocument === "function");
}

/**
 * Ensure the browser library offscreen document (`library/offscreen.html`) exists.
 * Implements the `{ zincEnsureDb: true }` contract in `CONTRACT.md`.
 *
 * Browsers without `chrome.offscreen` (such as Firefox MV3) fail gracefully with a
 * clear, actionable error instead of throwing an uncaught `TypeError`.
 */
export async function ensureOffscreenDocument(): Promise<void> {
	const offscreen = globalThis.chrome?.offscreen;
	if (!offscreen || typeof offscreen.createDocument !== "function") {
		throw new Error(
			"Offscreen API is not available in this browser (for example Firefox). Connect to Zinc Desktop or open the Zinc Library tab instead.",
		);
	}
	if (typeof offscreen.hasDocument === "function" && (await offscreen.hasDocument())) {
		return;
	}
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

const transport = new ZincTransport({
	ensureBrowserDb: () => ensureOffscreenDocument(),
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
			? obj.nativeHostName.trim()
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

	return {
		mode,
		desktopPort,
		nativeHostName,
		defaultCollectionKey,
		autoAttachPdf,
		showPageToast,
		autoDownloadTranslators,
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
			void action.setBadgeText({ ...target, text: "" });
		} catch {
			// tab may already be closed
		}
	}, ok ? 2_500 : 3_000);
	badgeTimers.set(key, timer);
}

function isCapturableUrl(url: string | undefined): url is string {
	if (!url) return false;
	return /^(https?|file):/i.test(url);
}

function looksLikePdfUrl(url: string): boolean {
	try {
		return /\.pdf$/i.test(new URL(url).pathname);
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

async function captureTabSnapshot(tab: ChromeTab): Promise<CapturedPage> {
	const url = tab.url || "";
	const fallback: CapturedPage = {
		url,
		title: tab.title || url,
		isPdf: looksLikePdfUrl(url),
		...(looksLikePdfUrl(url) ? { pdfUrl: url } : {}),
	};

	if (tab.id === undefined) return fallback;

	const injected = await ensureContentScript(tab.id);
	if (injected && globalThis.chrome?.tabs) {
		try {
			const res = (await globalThis.chrome.tabs.sendMessage(tab.id, {
				type: "zinc:capturePage",
			})) as { ok?: boolean; page?: CapturedPage } | undefined;
			if (res?.ok && res.page && res.page.url) {
				return res.page;
			}
		} catch {
			// Fall back to basic tab metadata (e.g. built-in PDF viewer)
		}
	}

	return fallback;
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

	const collectionsRes = await transport.listCollections(settings);

	const detected = tab?.id !== undefined ? tabDetections.get(tab.id) : undefined;
	const detectedMatchesTab = Boolean(detected && tab?.url && detected.url === tab.url);

	const activeTab: ActiveTabSummary | undefined = tab
		? {
				id: tab.id,
				url: tab.url,
				title: tab.title,
				favIconUrl: tab.favIconUrl,
				isPdf:
					(detectedMatchesTab && detected?.isPdf) ||
					(tab.url ? looksLikePdfUrl(tab.url) : false),
				...(detectedMatchesTab && detected
					? {
							detectedItemType: detected.itemType,
							detectedLabel: detected.label,
							hasPdf: detected.hasPdf,
						}
					: {}),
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
}): Promise<SaveResult> {
	const settings = await loadSettings();
	const tab = await resolveTab(opts.tabId);

	if (!tab || !isCapturableUrl(tab.url)) {
		const error = "Cannot save browser internal or empty pages.";
		flashBadge(false, tab?.id);
		return { ok: false, error };
	}

	const page = await captureTabSnapshot(tab);
	await sendTabToast(tab.id, settings, {
		status: "saving",
		title: "Saving to Zinc…",
		detail: page.title,
	});

	// `""` is an explicit "My Library" choice from the popup; only an omitted key (context menu,
	// shortcut) inherits the configured default collection.
	const collectionKey =
		opts.collectionKey !== undefined ? opts.collectionKey : settings.defaultCollectionKey;
	const result = await transport.savePage(settings, page, {
		collectionKey,
		tags: opts.tags,
		includePdf: opts.includePdf ?? settings.autoAttachPdf,
	});

	if (result.ok) {
		let finalResult: SaveResult = result;
		let toastDetail = result.title;
		const pdfNote = result.pdfError
			? ` · PDF not attached: ${result.pdfError}`
			: result.pdfAttached
				? " · PDF attached"
				: "";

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
			tabDetections.set(tab.id, refined);
			updateTabActionAppearance(tab.id, refined);
		}
		flashBadge(true, tab.id);
		await sendTabToast(tab.id, settings, {
			status: finalResult.duplicate ? "duplicate" : "success",
			title: finalResult.duplicate ? "Already in Zinc" : "Saved to Zinc",
			detail: finalResult.duplicate ? toastDetail : toastDetail + pdfNote,
		});
		return finalResult;
	} else {
		flashBadge(false, tab.id);
		await sendTabToast(tab.id, settings, {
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
}): Promise<SaveResult> {
	const settings = await loadSettings();
	const collectionKey =
		opts.collectionKey !== undefined ? opts.collectionKey : settings.defaultCollectionKey;

	const result = await transport.saveIdentifier(settings, opts.identifier, {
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
		await sendTabToast(opts.tabId, settings, {
			status: result.duplicate ? "duplicate" : "success",
			title: result.duplicate ? "Already in Zinc" : "Saved to Zinc",
			detail: result.title,
		});
	} else {
		flashBadge(false, opts.tabId);
		await sendTabToast(opts.tabId, settings, {
			status: "error",
			title: "Could not save identifier",
			detail: result.error,
		});
	}

	return result;
}

async function handleOpenLibrary(): Promise<{ ok: true; tabId?: number } | { ok: false; error: string }> {
	const runtime = globalThis.chrome?.runtime;
	const tabs = globalThis.chrome?.tabs;
	if (!runtime || !tabs) {
		return { ok: false, error: "Tabs API is unavailable" };
	}

	const settings = await loadSettings();
	const baseLibraryUrl = runtime.getURL(LIBRARY_PAGE_PATH);
	const libraryUrl =
		settings.mode === "browser" ? `${baseLibraryUrl}?mode=browser` : baseLibraryUrl;
	const existing = await tabs.query({ url: `${baseLibraryUrl}*` });
	const first = existing[0];
	if (first?.id !== undefined) {
		const updateProps =
			first.url && first.url !== libraryUrl ? { active: true, url: libraryUrl } : { active: true };
		await tabs.update(first.id, updateProps);
		if (first.windowId !== undefined) {
			await globalThis.chrome?.windows?.update(first.windowId, { focused: true });
		}
		return { ok: true, tabId: first.id };
	}

	const created = await tabs.create({ url: libraryUrl, active: true });
	return { ok: true, tabId: created.id };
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
					tabDetections.set(tabId, detection);
					updateTabActionAppearance(tabId, detection);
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
			case "zinc:openLibrary": {
				handleOpenLibrary().then(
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
			default:
				return false;
		}
	});
}

installBackgroundListeners();
