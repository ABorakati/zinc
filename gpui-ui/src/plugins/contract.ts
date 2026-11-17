// Shared contract for running Zotero plugins (.xpi, bootstrap.js) inside Zinc as plain JavaScript. Four parts code against it in
// parallel; each owns one folder and implements the signatures marked "implemented in <folder>/" (see README.md here).
// Types and constants only: no logic, so importing it costs nothing and never pulls one part's internals into another.
import type { Accessor, JSX } from "solid-js";
import type { ItemRow } from "../contracts";
import type { ZoteroItemData } from "../../../core/src/api-types";

// ---- constants ----

/** The Zotero version plugins see (Zotero.version, the strict_min/max_version check). */
export const ZOTERO_VERSION = "10.0.0";
/** Firefox platform version reported through Services.appinfo.platformVersion. */
export const PLATFORM_VERSION = "140.0";
export const HTML_NS = "http://www.w3.org/1999/xhtml";
export const XUL_NS = "http://www.mozilla.org/keymaster/gatekeeper/there.is.only.xul";
/** Folder names under os.tmpdir(): the untrusted plugin corpus, and Zinc's own scratch (unpacked plugins, prefs, test library). */
export const CORPUS_DIR_NAME = "zn-plugin-corpus";
export const WORK_DIR_NAME = "zn-plugins";
/** Loopback port for the in-process test core (never 23119/23120, which the user's apps own). */
export const TEST_CORE_PORT = 23187;
/** Prefix of item-list column ids contributed by plugins: `plugin:<pluginId>:<dataKey>` (never collides with Zotero field ids). */
export const PLUGIN_COLUMN_PREFIX = "plugin:";

/** Firefox bootstrap reasons, passed as the second argument of every lifecycle hook. */
export const BOOTSTRAP_REASON = {
	APP_STARTUP: 1,
	APP_SHUTDOWN: 2,
	ADDON_ENABLE: 3,
	ADDON_DISABLE: 4,
	ADDON_INSTALL: 5,
	ADDON_UNINSTALL: 6,
	ADDON_UPGRADE: 7,
	ADDON_DOWNGRADE: 8,
} as const;
export type BootstrapReason = (typeof BOOTSTRAP_REASON)[keyof typeof BOOTSTRAP_REASON];

// ---- loader/ : manifest, sandbox, lifecycle ----

/** manifest.json of a Zotero 7+ plugin (WebExtension-style; only the fields Zinc reads). */
export interface PluginManifest {
	manifest_version: number;
	name: string;
	version: string;
	description?: string;
	icons?: Record<string, string>;
	applications?: { zotero?: { id: string; update_url?: string; strict_min_version?: string; strict_max_version?: string } };
	/** some plugins use the newer key instead of `applications` */
	browser_specific_settings?: PluginManifest["applications"];
}

export type LifecycleHook = "install" | "startup" | "onMainWindowLoad" | "onMainWindowUnload" | "shutdown" | "uninstall";
/** First argument of install/startup/shutdown/uninstall (onMainWindowLoad/Unload get `{ window }` instead). */
export interface BootstrapData {
	id: string;
	version: string;
	/** "file:///.../<unpacked>/" with a trailing slash; plugins do loadSubScript(rootURI + "content/x.js") */
	rootURI: string;
	resourceURI?: { spec: string };
}

export type PluginState = "loaded" | "incompatible" | "started" | "failed" | "shutdown" | "uninstalled";
export type PrefValue = string | number | boolean;

/** A plugin's node:vm context. Only the globals the loader puts there are visible: never Bun, process, require or import. */
export interface PluginSandbox {
	/** the contextified global object (Zotero, Services, ChromeUtils, Components/Cc/Ci, IOUtils, PathUtils, console, ...) */
	global: Record<string, unknown>;
	/** evaluate a script in the context; `filename` shows in stack traces */
	run(code: string, filename: string): unknown;
	/** call a lifecycle hook if bootstrap.js defined it; a hook that throws rejects (the loader then marks the plugin failed) */
	call(hook: LifecycleHook, data: BootstrapData | { window: PluginWindow }, reason: BootstrapReason): Promise<void>;
}

export interface LoadedPlugin {
	id: string;
	version: string;
	name: string;
	/** the .xpi (or folder) it was loaded from, inside the corpus */
	source: string;
	/** absolute path of the unpacked plugin (under os.tmpdir()/WORK_DIR_NAME) */
	rootDir: string;
	rootURI: string;
	manifest: PluginManifest;
	sandbox: PluginSandbox;
	state: PluginState;
	/** why it is "incompatible" or "failed" */
	error?: string;
	/** defaults read from prefs.js (pref("extensions.x.y", value)) */
	prefDefaults: Record<string, PrefValue>;
	/** absolute paths of the .ftl files it registered (locale/<lang>/*.ftl and Zotero.ftl / document.l10n additions) */
	ftlFiles: string[];
}

/** Persistent preferences shared by all plugins (Zotero.Prefs and Services.prefs both read this). Full names: "extensions.x.y". */
export interface PluginPrefStore {
	get(name: string): PrefValue | undefined;
	set(name: string, value: PrefValue): void;
	clear(name: string): void;
	setDefault(name: string, value: PrefValue): void;
	/** called with the full pref name after any change under `prefix`; returns an unsubscribe function */
	observe(prefix: string, cb: (name: string) => void): () => void;
}

/** Fluent strings registered by plugins (and Zinc's own Zotero strings that plugins reference). */
export interface PluginL10n {
	addFiles(pluginId: string, ftlPaths: string[]): void;
	/** a message with its attributes (".label", ".tooltiptext"); null when no file defines it */
	format(id: string, args?: Record<string, unknown>): { value: string | null; attributes: Record<string, string> } | null;
}

/** App state the plugin layers may read or drive (ZoteroPane.getSelectedItems, launchURL, Zotero.Reader.open). */
export interface PluginUiHooks {
	selectedItemKeys(): string[];
	selectedCollectionKey(): string | null;
	/** the library being shown (1 = My Library) */
	libraryId(): number;
	selectItem(key: string): void;
	openUrl(url: string): void;
	openAttachment?(attachmentKey: string): void;
	notify(message: string, kind?: "info" | "error"): void;
}

/** What the loader hands to the Zotero layer and the managers: everything outside the plugin system goes through here. */
export interface PluginHostServices {
	/** the core's HTTP API, path relative to /api (gpui-ui/src/api.ts request, or an in-process core in tests) */
	request<T>(method: string, path: string, body?: unknown): Promise<T>;
	/** the only network path for plugin code (Zotero.HTTP.request routes here); the host may refuse a URL */
	fetch(url: string, init?: RequestInit): Promise<Response>;
	prefs: PluginPrefStore;
	l10n: PluginL10n;
	ui: PluginUiHooks;
	/** Zotero.DataDirectory.dir and Zotero.Profile.dir: scratch folders, never the user's real Zotero folders */
	dataDir: string;
	profileDir: string;
	log(level: "debug" | "info" | "warn" | "error", message: string, pluginId?: string): void;
	/** rootURI/resource://, chrome://<package>/ (registered via chrome.manifest or aomStartup.registerChrome) -> absolute file path */
	resolveURI(uri: string): string | null;
	/** the single main window (Zotero.getMainWindow); null before onMainWindowLoad */
	getMainWindow(): PluginWindow | null;
	plugins(): LoadedPlugin[];
	/** run when a plugin shuts down (the managers drop everything it registered) */
	onPluginShutdown(cb: (pluginId: string) => void): () => void;
}

export interface PluginHostOptions {
	request: PluginHostServices["request"];
	ui: PluginUiHooks;
	/** folder for prefs.json, dataDir and profileDir (default os.tmpdir()/WORK_DIR_NAME) */
	workDir?: string;
	fetch?: PluginHostServices["fetch"];
	log?: PluginHostServices["log"];
}

/** Everything a plugin is loaded into: one host and one Zotero object shared by all plugins (as in Zotero). */
export interface PluginEnv {
	host: PluginHostServices;
	zotero: ZoteroGlobal;
}

/** implemented in loader/ */
export type CreatePluginHost = (opts: PluginHostOptions) => PluginHostServices;
/** implemented in loader/: unpack, read manifest + prefs.js, check versions, build the sandbox, evaluate bootstrap.js (no hook run) */
export type LoadPlugin = (xpiOrDir: string, env: PluginEnv) => Promise<LoadedPlugin>;
/** implemented in loader/: run one hook, updating state/error. startup does not run onMainWindowLoad: as in Zotero, that is for
 *  windows opened later (plugins add themselves to open windows from startup). shutdown runs onMainWindowUnload first only for
 *  APP_SHUTDOWN (the window closes); otherwise the plugin's shutdown removes its own UI. */
export type RunLifecycle = (plugin: LoadedPlugin, hook: LifecycleHook, reason: BootstrapReason) => Promise<void>;

// ---- zotero/ : the Zotero.* object over Zinc's core ----

/** The `Zotero` global (Items, Item, Collections, Search, Prefs, Notifier, HTTP, File, Utilities, Promise, debug/log, ...). */
export type ZoteroGlobal = Record<string, unknown>;
/** implemented in zotero/ */
export type CreateZoteroGlobal = (host: PluginHostServices) => ZoteroGlobal;

/** Hooks the managers need that plugins must not see (kept off the global, looked up through zoteroInternals). */
export interface ZoteroInternals {
	/** a Zotero.Item for a list row, synchronous (getField works for what the row carries; dataProvider runs per cell) */
	itemFromRow(row: ItemRow): unknown;
	/** a Zotero.Item for full item data (item pane) */
	itemFromData(data: ZoteroItemData, libraryId: number): unknown;
	/** fire Zotero.Notifier observers, e.g. ("modify", "item", [id]) after an edit made in Zinc's UI */
	notify(event: string, type: string, ids: (number | string)[], extra?: Record<string, unknown>): void;
	/** resolves Zotero.initializationPromise / uiReadyPromise */
	markReady(stage: "init" | "ui"): void;
}
/** implemented in zotero/ (a WeakMap keyed by the global) */
export type GetZoteroInternals = (zotero: ZoteroGlobal) => ZoteroInternals;

// ---- dom/ : a small DOM (HTML + XUL subset) drawn onto GPUIX ----

export interface PluginEvent {
	type: string;
	target: PluginNode | null;
	currentTarget: PluginNode | null;
	bubbles: boolean;
	defaultPrevented: boolean;
	detail?: unknown;
	preventDefault(): void;
	stopPropagation(): void;
}
export type PluginListener = ((e: PluginEvent) => void) | { handleEvent(e: PluginEvent): void };

export interface PluginNode {
	readonly nodeType: number; // 1 element, 3 text, 8 comment, 9 document, 11 fragment
	readonly nodeName: string;
	parentNode: PluginNode | null;
	readonly childNodes: PluginNode[];
	readonly ownerDocument: PluginDocument | null;
	textContent: string | null;
	appendChild<T extends PluginNode>(child: T): T;
	insertBefore<T extends PluginNode>(child: T, ref: PluginNode | null): T;
	removeChild<T extends PluginNode>(child: T): T;
	remove(): void;
	addEventListener(type: string, fn: PluginListener, opts?: boolean | { capture?: boolean; once?: boolean }): void;
	removeEventListener(type: string, fn: PluginListener): void;
	dispatchEvent(e: PluginEvent): boolean;
}

export interface PluginElement extends PluginNode {
	readonly tagName: string;
	readonly localName: string;
	readonly namespaceURI: string | null;
	id: string;
	className: string;
	readonly children: PluginElement[];
	readonly classList: {
		add(...c: string[]): void;
		remove(...c: string[]): void;
		toggle(c: string, on?: boolean): boolean;
		contains(c: string): boolean;
	};
	/** inline style; property names camelCase, values CSS strings */
	readonly style: Record<string, string> & { setProperty(name: string, value: string): void };
	innerHTML: string;
	getAttribute(name: string): string | null;
	setAttribute(name: string, value: string): void;
	removeAttribute(name: string): void;
	hasAttribute(name: string): boolean;
	querySelector(sel: string): PluginElement | null;
	querySelectorAll(sel: string): PluginElement[];
	append(...nodes: (PluginNode | string)[]): void;
}

export interface PluginDocument extends PluginNode {
	readonly documentElement: PluginElement;
	readonly body: PluginElement | null;
	readonly defaultView: PluginWindow | null;
	createElement(tag: string): PluginElement;
	createElementNS(ns: string | null, tag: string): PluginElement;
	createXULElement(tag: string): PluginElement;
	createTextNode(text: string): PluginNode;
	createDocumentFragment(): PluginNode;
	getElementById(id: string): PluginElement | null;
	querySelector(sel: string): PluginElement | null;
	querySelectorAll(sel: string): PluginElement[];
	/** document.l10n (setAttributes / formatValue / translateFragment) backed by PluginHostServices.l10n */
	readonly l10n: unknown;
	/** called after any change in the tree (the renderer re-reads from there); returns an unsubscribe function */
	onMutation(cb: (target: PluginNode) => void): () => void;
}

/** The `window` plugins get in onMainWindowLoad and from Zotero.getMainWindow(): document, timers, ZoteroPane, DOM classes. */
export interface PluginWindow {
	readonly document: PluginDocument;
	closed: boolean;
	addEventListener(type: string, fn: PluginListener): void;
	removeEventListener(type: string, fn: PluginListener): void;
	[global: string]: unknown;
}

export interface PluginDocumentOptions {
	/** "html" for item-pane bodies and pref panes; "xul" for the main window (createXULElement, <menupopup> etc.) */
	kind: "html" | "xul";
	l10n?: PluginL10n;
	url?: string;
}
/** implemented in dom/ */
export type CreatePluginDocument = (opts: PluginDocumentOptions) => PluginDocument;
/** implemented in dom/: the window wrapping a document; `extra` adds globals (Zotero, ZoteroPane, MozXULElement) */
export type CreatePluginWindow = (doc: PluginDocument, extra: Record<string, unknown>) => PluginWindow;
/** implemented in dom/: parse HTML / XHTML (pref panes, innerHTML, DOMParser) into a fragment owned by `doc` */
export type ParsePluginMarkup = (doc: PluginDocument, markup: string, kind: "html" | "xhtml") => PluginNode;
/** implemented in dom/: draw a plugin element (and keep it in sync with mutations) as GPUIX host elements */
export type RenderPluginDom = (root: PluginElement) => JSX.Element;

// ---- managers/ : Zotero's plugin APIs mapped onto Zinc's registry ----

/** A column in the item list (Zotero.ItemTreeManager.registerColumn). Not sortable: the list sorts on the server. */
export interface ItemColumn {
	/** PLUGIN_COLUMN_PREFIX + pluginId + ":" + dataKey */
	id: string;
	label: string;
	pluginId: string;
	width?: number;
	/** cell text; must be cheap and synchronous (called while the list paints) */
	value(item: ItemRow): string;
}

export interface ItemPaneSectionContext {
	itemKey: string;
	item: ZoteroItemData;
	libraryId: number;
	editable: boolean;
	mode: "light" | "dark";
}
/** A section of the item pane (Zotero.ItemPaneManager.registerSection). */
export interface ItemPaneSection {
	id: string;
	pluginId: string;
	label: string | Accessor<string>;
	/** lucide name, or an absolute path of the plugin's image (resolved from chrome:// by the managers) */
	icon?: string;
	/** called when the pane shows an item; returns the section body (usually one element reused across items, filled by onRender) */
	render(ctx: ItemPaneSectionContext): PluginElement;
	/** the pane stopped showing the section (onDestroy) */
	destroy?(): void;
}

/** An extra row in the Info section (Zotero.ItemPaneManager.registerInfoRow). */
export interface InfoRow {
	id: string;
	pluginId: string;
	label: string | Accessor<string>;
	position?: "start" | "afterCreators" | "end";
	multiline?: boolean;
	value(item: ZoteroItemData): string;
	/** present when editable: commit the edited text */
	setValue?(item: ZoteroItemData, value: string): void | Promise<void>;
}

/** New functions managers/ adds to src/registry.ts (same upsert-by-id signal pattern as the existing extension points). */
export interface RegistryExtensions {
	registerItemColumn(c: ItemColumn): void;
	unregisterItemColumn(id: string): void;
	itemColumns: Accessor<ItemColumn[]>;
	registerItemPaneSection(s: ItemPaneSection): void;
	unregisterItemPaneSection(id: string): void;
	itemPaneSections: Accessor<ItemPaneSection[]>;
	registerInfoRow(r: InfoRow): void;
	unregisterInfoRow(id: string): void;
	infoRows: Accessor<InfoRow[]>;
	/** removal for the existing points, needed when a plugin shuts down */
	unregisterItemAction(id: string): void;
	unregisterCollectionAction(id: string): void;
	unregisterAppAction(id: string): void;
	unregisterSettingsSection(id: string): void;
}

/** implemented in managers/: puts ItemTreeManager, ItemPaneManager, MenuManager, PreferencePanes and Reader.registerEventListener on
 *  `zotero`; drops a plugin's registrations on host.onPluginShutdown. */
export type InstallManagers = (zotero: ZoteroGlobal, host: PluginHostServices) => void;
