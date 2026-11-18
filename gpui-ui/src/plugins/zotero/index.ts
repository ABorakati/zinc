// The `Zotero` global for plugins, over Zinc's core. See ../README.md for the contract and model.ts for the object model.
//
// What is here: Items/Item, Collections/Collection, Libraries, Search (subset), Prefs, Notifier, HTTP, File, Utilities (+ Internal),
// Date, Promise, ItemTypes/ItemFields/CreatorTypes, Tags.getColor, URI, Users, DB (transaction shim), Intl, debug/log, main-window
// accessors, launchURL, ProgressWindow (notifications), version and platform flags, initializationPromise / uiReadyPromise.
// Zotero.Translate (Search/Web/Import/Export) and Zotero.Translators run on the core's lookup/import/export/web routes (translate.ts).
// What is not: Zotero.Reader/Notes/Plugins/Attachments/Sync/Fulltext (other layers or out of scope), SQL access (Zotero.DB.queryAsync
// rejects), annotations as items, permanent item deletion (erase = trash), numeric ids that match Zotero's database.
import type { ZoteroItemData } from "../../../../core/src/api-types";
import type { ItemRow, Library } from "../../contracts";
import {
	PLATFORM_VERSION,
	ZOTERO_VERSION,
	type CreateZoteroGlobal,
	type GetZoteroInternals,
	type PluginHostServices,
	type ZoteroInternals,
} from "../contract";
import { createHttp } from "./http";
import { createIOUtils, createPathUtils, createZoteroFile } from "./io";
import { createModel } from "./model";
import { createNotifier } from "./notifier";
import { createPrefs } from "./prefs";
import { createSchema } from "./schema";
import { createTranslate, createTranslators } from "./translate";
import { createUtilities, createZoteroDate, ZoteroPromise } from "./utilities";

export { createIOUtils, createPathUtils };

/** ZoteroInternals plus what the host needs beyond the contract: cache access by key, preload, and an explicit init */
export interface ZoteroInternalsEx extends ZoteroInternals {
	/** the cached Zotero.Item for a Zinc key (null when never loaded) */
	itemByKey(key: string): unknown;
	/** the item for a key, fetching full data when needed (false when it does not exist) */
	itemByKeyAsync(key: string, libraryId?: number): Promise<unknown>;
	/** fill the cache with a library's top-level items (default My Library, capped) */
	preload(libraryId?: number, cap?: number): Promise<number>;
	/** schema + libraries + collections + tag colours; runs by itself right after createZoteroGlobal */
	init(): Promise<void>;
	/** resolves when init() has finished */
	ready: Promise<void>;
	/** re-read the collections of a library (after Zinc's UI changed them) */
	refreshCollections(libraryId?: number): Promise<void>;
}

const internals = new WeakMap<object, ZoteroInternalsEx>();
export const zoteroInternals: GetZoteroInternals = (zotero) => {
	const i = internals.get(zotero);
	if (!i) throw new Error("not a Zotero global made by createZoteroGlobal");
	return i;
};
/** same, with the host-side extras */
export const zoteroInternalsEx = (zotero: object): ZoteroInternalsEx => {
	const i = internals.get(zotero);
	if (!i) throw new Error("not a Zotero global made by createZoteroGlobal");
	return i;
};

export const createZoteroGlobal: CreateZoteroGlobal = (host: PluginHostServices) => {
	const log = (level: "debug" | "info" | "warn" | "error", msg: unknown) =>
		host.log(level, typeof msg === "string" ? msg : String((msg as Error)?.stack ?? msg));
	const schema = createSchema(host);
	const notifier = createNotifier(host);
	const model = createModel(host, schema, notifier.fire);
	const prefs = createPrefs(host);
	const translators = createTranslators(host);
	const translate = createTranslate({ host, model, translators, notify: notifier.fire });

	const init = defer<void>();
	const ui = defer<void>();
	let tagColors = new Map<string, { color: string; position: number }>();

	const libObj = (l: Library) => ({
		libraryID: l.id,
		id: l.id,
		libraryType: l.type,
		name: l.name,
		editable: l.editable,
		filesEditable: l.filesEditable,
		isGroup: l.type === "group",
		groupID: l.groupId,
		treeViewID: "L" + l.id,
	});
	const Libraries = {
		userLibraryID: 1,
		get userLibrary() {
			return Libraries.get(1);
		},
		get: (id: number) => {
			const l = model.libraries().find((x) => x.id === id);
			return l
				? libObj(l)
				: id === 1
					? libObj({ id: 1, type: "user", name: "My Library", editable: true, filesEditable: true })
					: false;
		},
		getAll: () => model.libraries().map(libObj),
		exists: (id: number) => id === 1 || model.libraries().some((l) => l.id === id),
		getName: (id: number) => model.libraries().find((l) => l.id === id)?.name ?? (id === 1 ? "My Library" : ""),
		isEditable: (id: number) => model.libraries().find((l) => l.id === id)?.editable ?? id === 1,
	};

	async function initialise(): Promise<void> {
		await schema.load();
		try {
			const { libraries } = await host.request<{ libraries: Library[] }>("GET", "/libraries");
			model.setLibraries(libraries);
		} catch (e) {
			log("warn", `libraries not loaded: ${(e as Error)?.message ?? e}`);
		}
		for (const l of model.libraries().length ? model.libraries() : [{ id: 1 } as Library]) {
			try {
				await model.loadCollections(l.id);
			} catch (e) {
				log("warn", `collections of library ${l.id} not loaded: ${(e as Error)?.message ?? e}`);
			}
		}
		try {
			const colors = await host.request<{ name: string; color: string; position: number }[]>("GET", "/tag-colors");
			tagColors = new Map(colors.map((c) => [c.name, { color: c.color, position: c.position }]));
		} catch {
			/* tag colours are optional */
		}
	}
	let readyPromise: Promise<void> | null = null;
	const runInit = () => (readyPromise ??= initialise().then(() => void init.resolve()));

	const win = () => host.getMainWindow();
	const Zotero: Record<string, unknown> = {
		version: ZOTERO_VERSION,
		platformVersion: PLATFORM_VERSION,
		platformMajorVersion: parseInt(PLATFORM_VERSION, 10),
		locale: "en-US",
		isMac: process.platform === "darwin",
		isWin: process.platform === "win32",
		isLinux: process.platform === "linux",
		isFx: true,
		isStandalone: true,
		isConnector: false,
		initializationPromise: init.promise,
		unlockPromise: init.promise,
		uiReadyPromise: ui.promise,

		Item: model.Item,
		Items: model.Items,
		Collection: model.Collection,
		Collections: model.Collections,
		Search: model.Search,
		Libraries,
		ItemTypes: schema.ItemTypes,
		ItemFields: schema.ItemFields,
		CreatorTypes: schema.CreatorTypes,
		Prefs: prefs,
		Translate: translate,
		Translators: translators,
		Notifier: notifier.api,
		HTTP: createHttp(host),
		File: createZoteroFile(host),
		Utilities: createUtilities(),
		Date: createZoteroDate(),
		Promise: ZoteroPromise,
		Tags: {
			getColor: (_libraryID: number, name: string) => tagColors.get(name) ?? false,
			getColors: () => new Map(tagColors),
		},
		URI: {
			getLibraryURI: (_id: number) => "http://zotero.org/users/local/library",
			getItemURI: (item: { key: string }) => `http://zotero.org/users/local/${item.key}/items/${item.key}`,
			getURIItemKey: (uri: string) => uri.split("/").pop() ?? false,
		},
		Users: { getCurrentUserID: () => false, getCurrentUsername: () => false, getCurrentName: () => "" },
		// no SQL: Zinc's database is not Zotero's schema. Transactions just run the function.
		DB: {
			executeTransaction: async <T>(fn: () => T | Promise<T>) => fn(),
			requireTransaction() {},
			inTransaction: () => false,
			queryAsync: () => Promise.reject(new Error("Zotero.DB.queryAsync is not supported")),
			valueQueryAsync: () => Promise.reject(new Error("Zotero.DB.valueQueryAsync is not supported")),
			columnQueryAsync: () => Promise.reject(new Error("Zotero.DB.columnQueryAsync is not supported")),
		},
		Profile: { dir: host.profileDir },
		DataDirectory: { dir: host.dataDir },
		Intl: {
			strings: new Proxy({}, { get: (_t, k) => String(k) }),
			getString: (key: string) => key,
			collation: new Intl.Collator("en", { numeric: true, sensitivity: "base" }),
			compare: (a: string, b: string) => a.localeCompare(b, "en", { numeric: true, sensitivity: "base" }),
		},
		ProgressWindow: class {
			private headline = "";
			changeHeadline(h: string) {
				this.headline = h;
			}
			show() {
				if (this.headline) host.ui.notify(this.headline, "info");
			}
			addLines(lines: string | string[]) {
				for (const l of ([] as string[]).concat(lines)) host.ui.notify(l, "info");
			}
			addDescription() {}
			startCloseTimer() {}
			close() {}
		},

		/** strings are not localised here: the key comes back with %S / %1$S placeholders filled */
		getString: (key: string, params?: unknown) => {
			const list = params === undefined ? [] : ([] as unknown[]).concat(params);
			let i = 0;
			return list.length ? key.replace(/%(\d\$)?S/g, () => String(list[i++] ?? "")) : key;
		},
		debug: (msg: unknown, _level?: number) => log("debug", msg),
		log: (msg: unknown, type = "info") => log(type === "error" ? "error" : type === "warning" ? "warn" : "info", msg),
		warn: (msg: unknown) => log("warn", msg),
		logError: (e: unknown) => log("error", e),
		getMainWindow: () => win(),
		getMainWindows: () => {
			const w = win();
			return w ? [w] : [];
		},
		getActiveZoteroPane: () => (win()?.ZoteroPane as unknown) ?? null,
		launchURL: (url: string) => host.ui.openUrl(url),
		alert: (_win: unknown, title: string, msg?: string) => host.ui.notify(msg ? `${title}: ${msg}` : title, "info"),
		getTempDirectory: () => ({ path: host.dataDir + "/tmp" }),
		// stubbed tracking of the app lifecycle plugins may call
		addShutdownListener: (cb: () => void) => host.onPluginShutdown(() => void cb()),
	};

	const hooks: ZoteroInternalsEx = {
		itemFromRow: (row: ItemRow) => model.itemFromRow(row, host.ui.libraryId()),
		itemFromData: (data: ZoteroItemData, libraryId: number) => model.itemFromData(data, libraryId),
		notify: (event, type, ids, extra) => notifier.fire(event, type, ids, extra),
		markReady(stage) {
			if (stage === "init") void runInit().catch((e) => (log("error", e), init.resolve()));
			else void runInit().finally(() => ui.resolve());
		},
		itemByKey: (key) => model.itemByKey(key),
		async itemByKeyAsync(key, libraryId = host.ui.libraryId()) {
			return model.Items.getByLibraryAndKeyAsync(libraryId, key);
		},
		preload: (libraryId, cap) => model.preload(libraryId, cap),
		init: runInit,
		get ready() {
			return init.promise;
		},
		refreshCollections: async (libraryId = 1) => void (await model.loadCollections(libraryId)),
	};
	internals.set(Zotero, hooks);
	// start loading the schema, libraries and collections right away: Zotero.initializationPromise resolves when they are in
	queueMicrotask(() => void runInit().catch((e) => (log("error", e), init.resolve())));
	return Zotero;
};

function defer<T>() {
	return ZoteroPromise.defer<T>();
}
