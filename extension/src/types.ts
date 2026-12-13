// SPDX-License-Identifier: Apache-2.0

import type { GdocsCiteItem } from "./gdocs_cite_core.ts";
import type { SearchResultCandidate } from "./multi_extract.ts";

export type { GdocsCiteItem } from "./gdocs_cite_core.ts";
export type { SearchResultCandidate } from "./multi_extract.ts";

/** Active backend selected by the 3-tier transport waterfall. */
export type TransportMode = "desktop" | "native" | "browser" | "offline";

/** User-configured transport preference. */
export type SettingsMode = "auto" | "desktop" | "native" | "browser";

/** User-configured theme preference for the Google Docs citation sidebar. */
export type GdocsThemeMode = "auto" | "light" | "dark";

/** User-configured citation engine choice for formatting citations and bibliographies. */
export type CiteEngineChoice = "auto" | "citeproc-rs" | "citeproc-js" | "hayagriva";

/** Explicit citation engine identifier accepted by Zinc Desktop's citation API. */
export type ConcreteCiteEngine = Exclude<CiteEngineChoice, "auto">;

export const CITE_ENGINE_CHOICES: readonly CiteEngineChoice[] = [
	"auto",
	"citeproc-rs",
	"citeproc-js",
	"hayagriva",
] as const;

/** Reference type selector for the live citation & bibliography preview in Options. */
export type CitePreviewRefType =
	| "journalArticle"
	| "book"
	| "bookSection"
	| "webpage"
	| "conferencePaper"
	| "thesis"
	| "all";

export const CITE_PREVIEW_REF_TYPES: readonly CitePreviewRefType[] = [
	"journalArticle",
	"book",
	"bookSection",
	"webpage",
	"conferencePaper",
	"thesis",
	"all",
] as const;

export interface ExtensionSettings {
	mode: SettingsMode;
	desktopPort: number;
	nativeHostName: string;
	defaultCollectionKey: string;
	autoAttachPdf: boolean;
	showPageToast: boolean;
	autoDownloadTranslators: boolean;
	gdocsSidebarEnabled: boolean;
	gdocsTheme: GdocsThemeMode;
	citeEngine: CiteEngineChoice;
	citeStyle: string;
}

export const DEFAULT_NATIVE_HOST_NAME = "org.zinc.connector_host";
export const LEGACY_NATIVE_HOST_NAME = "com.zotero_next.connector_host";

/**
 * Migrate the previous default native messaging host identifier to the current Zinc
 * identifier while leaving custom user-configured host names untouched.
 */
export function normalizeNativeHostName(raw: string): string {
	const trimmed = raw.trim();
	return trimmed === LEGACY_NATIVE_HOST_NAME ? DEFAULT_NATIVE_HOST_NAME : trimmed;
}

export const DEFAULT_SETTINGS: ExtensionSettings = {
	mode: "auto",
	desktopPort: 23120,
	nativeHostName: DEFAULT_NATIVE_HOST_NAME,
	defaultCollectionKey: "",
	autoAttachPdf: true,
	showPageToast: true,
	autoDownloadTranslators: false,
	gdocsSidebarEnabled: true,
	gdocsTheme: "auto",
	citeEngine: "auto",
	citeStyle: "apa",
};

export const STORAGE_KEY_SETTINGS = "zincSettings";
export const STORAGE_KEY_RECENT_SAVES = "zincRecentSaves";
export const STORAGE_KEY_TRANSLATOR_CACHE = "zincTranslatorCache";
export const STORAGE_KEY_GDOCS_STYLE = "zincGdocsStyle";
export const STORAGE_KEY_GDOCS_DESKTOP_THEME = "zincGdocsDesktopTheme";
export const MAX_RECENT_SAVES = 15;

export interface CollectionSummary {
	key: string;
	name: string;
	parentKey?: string | null;
	itemCount?: number;
	libraryId?: number;
}

export interface RecentSave {
	key: string;
	title: string;
	itemType?: string;
	url?: string;
	identifier?: string;
	collectionKey?: string;
	mode: TransportMode;
	duplicate?: boolean;
	savedAt: number;
}

export interface CapturedPage {
	url: string;
	canonicalUrl?: string;
	title: string;
	html?: string;
	selection?: string;
	isPdf: boolean;
	pdfUrl?: string;
	favIconUrl?: string;
}

export interface MatchedTranslatorSummary {
	id: string;
	label: string;
	cached: boolean;
	executed: boolean;
	targetRuntime?: "desktop" | "native" | "wasm";
	detectedType?: string;
	extractedItem?: Record<string, unknown>;
}

export interface TranslatorCatalogStatus {
	installed: boolean;
	availableCount: number;
	indexedCount: number;
	cachedCount: number;
	commitSha?: string;
	indexFetchedAt?: number;
	updatedAt?: number;
	cacheBytes: number;
	stale: boolean;
}

export type SaveResult =
	| {
		ok: true;
		key: string;
		title: string;
		itemType?: string;
		duplicate?: boolean;
		mode: TransportMode;
		pdfUrl?: string;
		/** Key of the stored PDF attachment when Zinc reports one. */
		pdfAttachmentKey?: string;
		/** `true` only when Zinc downloaded the PDF and stored it as an attachment. */
		pdfAttached?: boolean;
		/** Why a requested PDF could not be attached; the item itself was still saved. */
		pdfError?: string;
		matchedTranslator?: MatchedTranslatorSummary;
	}
	| {
		ok: false;
		error: string;
		mode?: TransportMode;
	};

export interface ExistingPdfAttachment {
	key: string;
	title: string;
	contentType: string;
	hasFile: boolean;
}

export interface ExistingItemMatch {
	key: string;
	title: string;
	itemType: string;
	collections: string[];
	pdfAttachment?: ExistingPdfAttachment;
}

export interface ActiveTabSummary {
	id?: number;
	url?: string;
	title?: string;
	favIconUrl?: string;
	isPdf?: boolean;
	detectedItemType?: string;
	detectedLabel?: string;
	hasPdf?: boolean;
	doi?: string;
	pmid?: string;
	arxivId?: string;
	canonicalUrl?: string;
	existingItem?: ExistingItemMatch;
}

export interface PopupState {
	ok: true;
	mode: TransportMode;
	desktopVersion?: string;
	collections: CollectionSummary[];
	recentSaves: RecentSave[];
	activeTab?: ActiveTabSummary;
	settings?: ExtensionSettings;
	error?: string;
}

// ---------------------------------------------------------------------------
// Popup & Options <-> Background RPC Messages
// ---------------------------------------------------------------------------

export interface GetStateMessage {
	type: "zinc:getState";
	tabId?: number;
}

export interface SaveCurrentTabMessage {
	type: "zinc:saveCurrentTab";
	tabId?: number;
	collectionKey?: string;
	tags?: string[];
	includePdf?: boolean;
	fromPopup?: boolean;
}

export interface SaveIdentifierMessage {
	type: "zinc:saveIdentifier";
	identifier: string;
	collectionKey?: string;
	tags?: string[];
	fromPopup?: boolean;
}

export interface OpenPdfMessage {
	type: "zinc:openPdf";
	itemKey: string;
	attachmentKey: string;
}

export interface RevealItemMessage {
	type: "zinc:revealItem";
	itemKey: string;
}

export interface AttachPdfToExistingMessage {
	type: "zinc:attachPdfToExisting";
	tabId?: number;
	itemKey: string;
}

export interface FetchPdfBytesMessage {
	type: "zinc:fetchPdfBytes";
	pdfUrl: string;
}

export type FetchPdfBytesResponse =
	| { ok: true; dataBase64: string; filename: string; byteLength: number }
	| { ok: false; error: string };

export interface OpenLibraryMessage {
	type: "zinc:openLibrary";
	itemKey?: string;
}

export interface RevealInWebMessage {
	type: "zinc:revealInWeb";
	itemKey: string;
}

/** Popup → background: list the result rows of the search page in a tab. */
export interface GetSearchResultsMessage {
	type: "zinc:getSearchResults";
	tabId?: number;
}

/** Popup → background: save the ticked search results one after another. */
export interface SaveBatchItemsMessage {
	type: "zinc:saveBatchItems";
	tabId?: number;
	items: SearchResultCandidate[];
	collectionKey?: string;
	tags?: string[];
	includePdf?: boolean;
	fromPopup?: boolean;
}

export type GetSearchResultsResponse =
	| { ok: true; items: SearchResultCandidate[] }
	| { ok: false; error: string };

export type BatchSaveResponse =
	| {
		ok: true;
		saved: number;
		duplicates: number;
		failed: number;
		pdfsAttached: number;
		results: Array<{
			id: string;
			title: string;
			ok: boolean;
			duplicate?: boolean;
			pdfAttached?: boolean;
			key?: string;
			error?: string;
		}>;
	}
	| { ok: false; error: string };

export interface GetSettingsMessage {
	type: "zinc:getSettings";
}

export interface SaveSettingsMessage {
	type: "zinc:saveSettings";
	settings: Partial<ExtensionSettings>;
}

export interface GetTranslatorStatusMessage {
	type: "zinc:getTranslatorStatus";
}

export interface SyncTranslatorsMessage {
	type: "zinc:syncTranslators";
	force?: boolean;
	downloadAll?: boolean;
}

export interface ClearTranslatorCacheMessage {
	type: "zinc:clearTranslatorCache";
}

// ---------------------------------------------------------------------------
// Google Docs Citation RPC Types
// ---------------------------------------------------------------------------

export interface CiteSearchItem {
	key: string;
	title: string;
	itemType?: string;
	creators?: string;
	year?: string;
	publication?: string;
	citekey?: string;
}

export interface CiteSearchData {
	query: string;
	total: number;
	items: CiteSearchItem[];
}

export interface CiteStyleSummary {
	id: string;
	title: string;
	category?: string;
	format?: string;
	defaultLocale?: string;
	isCustom?: boolean;
}

export interface CiteStylesData {
	styles: CiteStyleSummary[];
}

export interface CiteDocumentClusterInput {
	id?: string;
	items: GdocsCiteItem[];
	noteIndex?: number;
	unsorted?: boolean;
}

export interface CiteDocumentPayload {
	style: string;
	locale?: string;
	engine?: ConcreteCiteEngine;
	format?: "html" | "text";
	wantBibliography?: boolean;
	docId?: string;
	citations?: Array<CiteDocumentClusterInput | GdocsCiteItem[]>;
	clusters?: Array<CiteDocumentClusterInput | GdocsCiteItem[]>;
	itemKeys?: string[];
	items?: Array<Record<string, unknown>>;
}

export interface CiteDocumentData {
	citations: string[];
	bibliography: string;
	style: string;
	engine?: string;
	citationCount: number;
}

export type CiteRpcResponse<T> =
	| { ok: true; data: T; mode?: TransportMode }
	| { ok: false; error: string; mode?: TransportMode };

export interface GdocsCiteSearchMessage {
	type: "zinc:gdocs:citeSearch";
	query: string;
	limit?: number;
}

export interface GdocsCiteStylesMessage {
	type: "zinc:gdocs:citeStyles";
}

export interface GdocsCiteDocumentMessage {
	type: "zinc:gdocs:citeDocument";
	payload?: CiteDocumentPayload;
	style?: string;
	locale?: string;
	engine?: ConcreteCiteEngine;
	format?: "html" | "text";
	wantBibliography?: boolean;
	docId?: string;
	citations?: Array<CiteDocumentClusterInput | GdocsCiteItem[]>;
	clusters?: Array<CiteDocumentClusterInput | GdocsCiteItem[]>;
	itemKeys?: string[];
	items?: Array<Record<string, unknown>>;
}

export interface OptionsCiteStylesMessage {
	type: "zinc:options:citeStyles";
}

export interface OptionsCitePreviewMessage {
	type: "zinc:options:citePreview";
	style: string;
	engine?: CiteEngineChoice;
	locale?: string;
	refType?: CitePreviewRefType;
}

export interface DesktopUiThemeData {
	available: boolean;
	dark: boolean;
	name?: string;
	canvas?: string;
	topbar?: string;
	card?: string;
	page?: string;
	muted?: string;
	ink?: string;
	ink2?: string;
	ink3?: string;
	border?: string;
	borderSoft?: string;
	input?: string;
	secondary?: string;
	secondaryHover?: string;
	secondaryInk?: string;
	primary?: string;
	primaryDeep?: string;
	onPrimary?: string;
	primarySoft?: string;
	primaryTint?: string;
	primaryLine?: string;
	journal?: string;
	ruleTop?: string;
	errorSoft?: string;
	errorInk?: string;
	fontSans?: string;
	fontTitle?: string;
	fontMono?: string;
	[key: string]: unknown;
}

export interface GdocsUiThemeMessage {
	type: "zinc:gdocs:uiTheme";
}

export interface GdocsOpenOptionsMessage {
	type: "zinc:gdocs:openOptions";
}

export type ExtensionRpcRequest =
	| GetStateMessage
	| SaveCurrentTabMessage
	| SaveIdentifierMessage
	| OpenLibraryMessage
	| RevealInWebMessage
	| GetSearchResultsMessage
	| SaveBatchItemsMessage
	| OpenPdfMessage
	| RevealItemMessage
	| AttachPdfToExistingMessage
	| GetSettingsMessage
	| SaveSettingsMessage
	| GetTranslatorStatusMessage
	| SyncTranslatorsMessage
	| ClearTranslatorCacheMessage
	| GdocsCiteSearchMessage
	| GdocsCiteStylesMessage
	| GdocsCiteDocumentMessage
	| GdocsUiThemeMessage
	| GdocsOpenOptionsMessage
	| OptionsCiteStylesMessage
	| OptionsCitePreviewMessage;

export type GetStateResponse = PopupState | { ok: false; error: string };
export type SaveCurrentTabResponse = SaveResult;
export type SaveIdentifierResponse = SaveResult;
export type OpenLibraryResponse = { ok: true; tabId?: number } | { ok: false; error: string };
export type SettingsResponse =
	| { ok: true; settings: ExtensionSettings }
	| { ok: false; error: string };
export type TranslatorStatusResponse =
	| { ok: true; status: TranslatorCatalogStatus }
	| { ok: false; error: string };

// ---------------------------------------------------------------------------
// Background <-> Content Script Messages
// ---------------------------------------------------------------------------

export type ToastStatus = "saving" | "success" | "duplicate" | "error";

export interface ToastMessage {
	type: "zinc:toast";
	status: ToastStatus;
	title: string;
	detail?: string;
	durationMs?: number;
}

export interface CapturePageMessage {
	type: "zinc:capturePage";
}

export interface ExtractSearchResultsMessage {
	type: "zinc:extractSearchResults";
}

export type ContentScriptMessage =
	| ToastMessage
	| CapturePageMessage
	| FetchPdfBytesMessage
	| ExtractSearchResultsMessage;

// ---------------------------------------------------------------------------
// Browser-Library Offscreen Contract Messages (CONTRACT.md)
// ---------------------------------------------------------------------------

export interface EnsureDbMessage {
	zincEnsureDb: true;
}

export interface StorageProxyMessage {
	zincStorage: {
		op: "get" | "set" | "remove";
		name: string;
		value?: unknown;
	};
}

// ---------------------------------------------------------------------------
// Framed Port Wire Protocol Types (zn-connector-host & db-worker.js)
// ---------------------------------------------------------------------------

export type WireFormField =
	| { text: string }
	| { upload: string; type?: string; filename?: string; asText?: boolean }
	| { b64: string; type?: string; filename?: string };

export type WireBody =
	| { kind: "text"; text: string }
	| { kind: "b64"; data: string }
	| { kind: "upload"; uid: string }
	| { kind: "form"; fields: Record<string, WireFormField> };

export interface HelloRequestFrame {
	t: "hello";
	id: string | number;
}

export interface HelloReplyFrame {
	t: "hello";
	id: string | number;
	version: string;
	db?: string | null;
	pid: number;
	proto: number;
}

export interface RequestFrame {
	t: "req";
	id: string | number;
	method: string;
	http?: string;
	path?: string;
	query?: string;
	headers?: Record<string, string>;
	body?: WireBody;
}

export interface UploadChunkFrame {
	t: "up";
	uid: string;
	seq: number;
	last: boolean;
	data: string;
}

export interface DropUploadFrame {
	t: "drop";
	uid: string;
}

export interface ResponseHeaderFrame {
	t: "res";
	id: string | number;
	status: number;
	headers: Record<string, string>;
	n: number;
}

export interface ResponseChunkFrame {
	t: "rc";
	id: string | number;
	seq: number;
	data: string;
}

export interface ChangedFrame {
	t: "changed";
	dataVersion: number;
}

export type ClientWireFrame =
	| HelloRequestFrame
	| RequestFrame
	| UploadChunkFrame
	| DropUploadFrame;

export type HostWireFrame =
	| HelloReplyFrame
	| ResponseHeaderFrame
	| ResponseChunkFrame
	| ChangedFrame;

export interface ProtocolResponse {
	status: number;
	headers: Record<string, string>;
	body: Uint8Array;
}

// ---------------------------------------------------------------------------
// Minimal Clean-Room Chrome MV3 Interfaces (zero external @types/chrome dep)
// ---------------------------------------------------------------------------

export interface ChromeEvent<T extends (...args: never[]) => unknown> {
	addListener(callback: T): void;
	removeListener(callback: T): void;
}

export interface PortLike {
	name: string;
	sender?: ChromeMessageSender;
	postMessage(message: unknown): void;
	disconnect(): void;
	onMessage: ChromeEvent<(message: unknown, port: PortLike) => void>;
	onDisconnect: ChromeEvent<(port: PortLike) => void>;
}

export interface ChromeMessageSender {
	id?: string;
	url?: string;
	tab?: ChromeTab;
}

export interface ChromeTab {
	id?: number;
	url?: string;
	title?: string;
	favIconUrl?: string;
	windowId?: number;
	active?: boolean;
}

export interface ChromeContextMenuInfo {
	menuItemId: string | number;
	linkUrl?: string;
	pageUrl?: string;
	frameUrl?: string;
	selectionText?: string;
}

export interface ChromeApi {
	runtime: {
		id: string;
		lastError?: { message?: string };
		getURL(path: string): string;
		connect(connectInfo?: { name?: string }): PortLike;
		connectNative(application: string): PortLike;
		onConnect?: ChromeEvent<(port: PortLike) => void>;
		sendMessage<T = unknown>(message: unknown): Promise<T>;
		onMessage: ChromeEvent<
			(
				message: unknown,
				sender: ChromeMessageSender,
				sendResponse: (response?: unknown) => void,
			) => boolean | void
		>;
		onInstalled: ChromeEvent<(details: { reason: string }) => void>;
	};
	storage: {
		local: {
			get(keys?: string | string[] | Record<string, unknown> | null): Promise<Record<string, unknown>>;
			set(items: Record<string, unknown>): Promise<void>;
			remove(keys: string | string[]): Promise<void>;
		};
		onChanged?: ChromeEvent<
			(
				changes: Record<string, { oldValue?: unknown; newValue?: unknown }>,
				areaName: string,
			) => void
		>;
	};
	offscreen?: {
		hasDocument?: () => Promise<boolean>;
		createDocument(options: {
			url: string;
			reasons: string[];
			justification: string;
		}): Promise<void>;
	};
	tabs: {
		query(queryInfo: {
			active?: boolean;
			currentWindow?: boolean;
			url?: string | string[];
		}): Promise<ChromeTab[]>;
		get(tabId: number): Promise<ChromeTab>;
		create(createProperties: { url: string; active?: boolean }): Promise<ChromeTab>;
		update(tabId: number, updateProperties: { active?: boolean; url?: string }): Promise<ChromeTab>;
		sendMessage<T = unknown>(tabId: number, message: unknown): Promise<T>;
		onRemoved?: ChromeEvent<(tabId: number) => void>;
		onUpdated?: ChromeEvent<
			(tabId: number, changeInfo: { status?: string; url?: string }, tab: ChromeTab) => void
		>;
	};
	windows?: {
		update(windowId: number, updateInfo: { focused?: boolean }): Promise<unknown>;
	};
	scripting?: {
		executeScript<T = unknown>(injection: {
			target: { tabId: number };
			files?: string[];
			func?: (...args: never[]) => T;
		}): Promise<Array<{ frameId?: number; result?: T }>>;
	};
	contextMenus?: {
		removeAll(callback?: () => void): void;
		create(createProperties: {
			id: string;
			title: string;
			contexts: string[];
		}): void;
		onClicked: ChromeEvent<(info: ChromeContextMenuInfo, tab?: ChromeTab) => void>;
	};
	action?: {
		setIcon?(details: { path?: Record<string, string>; tabId?: number }): Promise<void> | void;
		setTitle?(details: { title: string; tabId?: number }): Promise<void> | void;
		setBadgeText(details: { text: string; tabId?: number }): Promise<void> | void;
		setBadgeBackgroundColor(details: { color: string; tabId?: number }): Promise<void> | void;
		setBadgeTextColor?(details: { color: string; tabId?: number }): Promise<void> | void;
	};
	permissions?: {
		contains?(permissions: { origins?: string[]; permissions?: string[] }): Promise<boolean>;
		request?(permissions: { origins?: string[]; permissions?: string[] }): Promise<boolean>;
	};
}

declare global {
	// eslint-disable-next-line no-var
	var chrome: ChromeApi | undefined;
}
