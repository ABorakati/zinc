// Pieces of Zotero's environment no single layer owns, which the corpus needs before it does anything visible:
//   Zotero.Plugins          addObserver/removeObserver (the toolkit template shuts itself down from there), getRootURI, getName
//   Localization            Firefox's Fluent class (`new Localization(["x-addon.ftl"], true)`), over host.l10n
//   ES modules              chrome://zotero/content/zotero.mjs ({ Zotero }), resource://zotero/concurrentCaller.mjs (ConcurrentCaller),
//                           chrome://zotero/content/modules/filePicker.mjs (FilePicker: every dialog reports "cancelled")
import { BOOTSTRAP_REASON, type PluginHostServices, type ZoteroGlobal } from "./contract";
import { compatRequire, type TreeContext } from "./compat/index";
import { registerModule } from "./loader/index";

type Observer = Partial<Record<"install" | "startup" | "shutdown" | "uninstall", (data: object, reason: number) => unknown>>;

/** Zotero.Plugins. Observers hear "shutdown" after a plugin shut down (any reason; the loader does not pass it on). */
export function createPluginsApi(host: PluginHostServices) {
	const observers = new Set<Observer>();
	host.onPluginShutdown((id) => {
		const p = host.plugins().find((x) => x.id === id);
		const data = { id, version: p?.version ?? "", rootURI: p?.rootURI ?? "", resourceURI: { spec: p?.rootURI ?? "" } };
		for (const o of [...observers]) {
			try {
				const r = o.shutdown?.(data, BOOTSTRAP_REASON.ADDON_DISABLE);
				if (r && typeof (r as Promise<unknown>).catch === "function")
					(r as Promise<unknown>).catch((e) => host.log("warn", `Zotero.Plugins observer: ${e}`));
			} catch (e) {
				host.log("warn", `Zotero.Plugins observer: ${e instanceof Error ? e.message : e}`);
			}
		}
	});
	const find = (id: string) => host.plugins().find((p) => p.id === id);
	return {
		addObserver: (o: Observer) => void observers.add(o),
		removeObserver: (o: Observer) => void observers.delete(o),
		getRootURI: async (id: string) => find(id)?.rootURI ?? null,
		getName: async (id: string) => find(id)?.name ?? null,
		getVersion: async (id: string) => find(id)?.version ?? null,
		getAllPluginIDs: async () => host.plugins().map((p) => p.id),
		getIconURI: async () => null,
	};
}

type Key = string | { id: string; args?: Record<string, unknown> };
const keyOf = (k: Key) => (typeof k === "string" ? { id: k, args: undefined } : k);

/** Firefox's `Localization` (Fluent) class over the host's strings. `insertFTL` makes a resource file known (by name, as plugins pass it). */
export function createLocalizationClass(host: PluginHostServices, insertFTL: (file: string) => void) {
	const msg = (k: Key) => {
		const { id, args } = keyOf(k);
		const m = host.l10n.format(id, args);
		return m ? { value: m.value, attributes: Object.entries(m.attributes).map(([name, value]) => ({ name, value })) } : null;
	};
	const value = (k: Key) => host.l10n.format(keyOf(k).id, keyOf(k).args)?.value ?? null;
	return class Localization {
		constructor(resourceIds: string[] = [], _sync = false) {
			this.addResourceIds(resourceIds);
		}
		addResourceIds(ids: (string | { path: string })[]) {
			for (const r of ids ?? []) {
				try {
					insertFTL(typeof r === "string" ? r : r.path);
				} catch {
					/* a file nobody ships: its strings stay missing */
				}
			}
		}
		removeResourceIds() {
			return 0;
		}
		formatValueSync = (id: string, args?: Record<string, unknown>) => value({ id, args });
		formatValuesSync = (keys: Key[]) => keys.map(value);
		formatMessagesSync = (keys: Key[]) => keys.map(msg);
		formatValue = async (id: string, args?: Record<string, unknown>) => value({ id, args });
		formatValues = async (keys: Key[]) => keys.map(value);
		formatMessages = async (keys: Key[]) => keys.map(msg);
	};
}

/** What Zotero.Reader has besides the event API (managers/reader.tsx): Zinc's reader tabs are not exposed to plugins, so the list of
 *  open readers is empty and opening one from a plugin is refused. */
export function readerExtras() {
	return {
		_readers: [] as unknown[],
		getByTabID: () => undefined,
		getWindowStates: () => [],
		open: () => Promise.reject(new Error("Zotero.Reader.open is not supported in Zinc")),
	};
}

/** Zotero objects plugins patch or poke at startup that have no counterpart in Zinc: present so startup gets through, inert otherwise.
 *  Zotero.Notes (note editor instances: Zinc's note editor is not Zotero's), Zotero.UIProperties (CSS root registration). */
export function zoteroStubs() {
	return {
		Notes: {
			_editorInstances: [] as unknown[],
			registerEditorInstance() {},
			unregisterEditorInstance() {},
			getByTabID: () => undefined,
			toggleSidebar() {},
			setSidebarWidth() {},
			getSidebarWidth: () => 0,
			getSidebarOpen: () => false,
			open: () => Promise.reject(new Error("Zotero.Notes.open is not supported in Zinc")),
			updateURIs: () => Promise.resolve(),
		},
		UIProperties: { registerRoot() {}, unregisterRoot() {}, set() {}, setAll() {} },
	};
}

/** Window objects of the same kind (Zotero_File_Interface's export, which better-notes patches). */
export function windowStubs(host: PluginHostServices) {
	// Zotero's trees read the library through the Zotero object plugins see: the main window's, looked up when a tree is made
	const trees: TreeContext = { host, zotero: () => host.getMainWindow()?.Zotero };
	return {
		Zotero_File_Interface: {
			exportItems: () => host.ui.notify("Use Zinc's Export menu to export items", "info"),
			exportCollection: () => host.ui.notify("Use Zinc's Export menu to export a collection", "info"),
			exportFile: () => host.ui.notify("Use Zinc's Export menu to export the library", "info"),
		},
		// Zotero's window has a CommonJS require for its React components: Zinc has stand-ins for react, react-dom, react-intl, components/virtualized-table and components/icons (compat/), nothing else
		require: (id: string) => compatRequire(id, trees),
	};
}

/** resource://zotero/concurrentCaller.mjs: run async functions with at most `numConcurrent` at a time. */
class ConcurrentCaller {
	private queue: (() => void)[] = [];
	private running = 0;
	private stopped = false;
	private numConcurrent: number;
	private delay: number;
	constructor(opts: { numConcurrent?: number; delay?: number } | number = {}) {
		const o = typeof opts === "number" ? { numConcurrent: opts } : opts;
		this.numConcurrent = Math.max(1, o.numConcurrent ?? 1);
		this.delay = o.delay ?? 0;
	}
	setLogger() {}
	stop() {
		this.stopped = true;
		this.queue = [];
	}
	wait(): Promise<void> {
		return new Promise((resolve) => {
			const check = () => (this.running === 0 && this.queue.length === 0 ? resolve() : setTimeout(check, 20));
			check();
		});
	}
	start<T>(fns: (() => T | Promise<T>) | (() => T | Promise<T>)[]): Promise<unknown> {
		if (Array.isArray(fns)) return Promise.allSettled(fns.map((f) => this.one(f)));
		return this.one(fns);
	}
	private one<T>(fn: () => T | Promise<T>): Promise<T> {
		return new Promise<T>((resolve, reject) => {
			const go = () => {
				if (this.stopped) return reject(new Error("ConcurrentCaller stopped"));
				this.running++;
				Promise.resolve()
					.then(fn)
					.then(resolve, reject)
					.finally(() => {
						this.running--;
						const next = this.queue.shift();
						if (next) setTimeout(next, this.delay);
					});
			};
			if (this.running < this.numConcurrent) go();
			else this.queue.push(go);
		});
	}
}

/** chrome://zotero/content/modules/filePicker.mjs: Zinc has no dialog to give plugin code, so every picker reports "cancelled". */
function createFilePicker(host: PluginHostServices) {
	return class FilePicker {
		static readonly modeOpen = 0;
		static readonly modeSave = 1;
		static readonly modeGetFolder = 2;
		static readonly modeOpenMultiple = 3;
		static readonly returnOK = 0;
		static readonly returnCancel = 1;
		static readonly returnReplace = 2;
		static readonly filterAll = 1;
		static readonly filterHTML = 4;
		static readonly filterText = 8;
		static readonly filterImages = 16;
		static readonly filterXML = 32;
		file: string | null = null;
		files: string[] = [];
		defaultString = "";
		defaultExtension = "";
		displayDirectory: string | null = null;
		init() {}
		appendFilter() {}
		appendFilters() {}
		async show() {
			host.ui.notify("Choosing a file from a plugin is not supported in Zinc yet", "info");
			return FilePicker.returnCancel;
		}
	};
}

/** Make the Zotero-side modules importable by every plugin (ChromeUtils.importESModule). */
export function registerZoteroModules(host: PluginHostServices, zotero: ZoteroGlobal): void {
	registerModule(host, "chrome://zotero/content/zotero.mjs", { Zotero: zotero });
	registerModule(host, "resource://zotero/concurrentCaller.mjs", { ConcurrentCaller });
	registerModule(host, "chrome://zotero/content/modules/filePicker.mjs", { FilePicker: createFilePicker(host) });
}
