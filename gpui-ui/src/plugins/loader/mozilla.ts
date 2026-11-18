// The Mozilla globals plugins expect (Services, ChromeUtils, Components/Cc/Ci/Cu) as small JS objects over the host.
// Only what the corpus uses is real; everything else is an `unsupported()` stand-in that throws when called.
import { platform } from "node:os";
import { PLATFORM_VERSION, ZOTERO_VERSION, type PluginHostServices } from "../contract";
import { createConsole } from "./console";
import { hostInternals } from "./host";
import { fileURIToPath } from "./paths";
import { unsupported } from "./unsupported";
import { compareVersions } from "./version";

export interface MozContext {
	host: PluginHostServices;
	pluginId: string;
	/** the plugin sandbox's global (what loadSubScript runs in by default) */
	loadSubScript(url: string, target?: object): void;
	/** remember something to undo when the plugin shuts down */
	track(undo: () => void): void;
	/** the sandbox's global object (Cu.getGlobalForObject of a plain object) */
	global?: Record<string, unknown>;
	/** the plugin membrane's unwrap-for-logging (identity without a membrane) */
	raw?: (v: unknown) => unknown;
}

const OS_NAME = { win32: "WINNT", darwin: "Darwin", linux: "Linux" } as Record<string, string>;

/** one protocol handler object per host and scheme, shared by all plugins (as Firefox's handlers are) */
const handlers = new WeakMap<PluginHostServices, Map<string, object>>();
function protocolHandler(host: PluginHostServices, scheme: string): object {
	let m = handlers.get(host);
	if (!m) handlers.set(host, (m = new Map()));
	let h = m.get(scheme);
	if (!h) {
		const inner = { scheme, _extensions: {} as Record<string, unknown> };
		m.set(scheme, (h = { scheme, wrappedJSObject: inner, defaultPort: -1 }));
	}
	return h;
}
const PREF_STRING = 32;
const PREF_INT = 64;
const PREF_BOOL = 128;

function uriObject(spec: string) {
	const u = new URL(spec);
	return {
		spec: u.href,
		asciiSpec: u.href,
		scheme: u.protocol.replace(/:$/, ""),
		host: u.hostname,
		port: u.port ? Number(u.port) : -1,
		prePath: u.origin === "null" ? `${u.protocol}//` : u.origin,
		pathQueryRef: u.pathname + u.search + u.hash,
		filePath: u.protocol === "file:" ? (fileURIToPath(u.href) ?? u.pathname) : u.pathname,
		resolve: (rel: string) => new URL(rel, u).href,
		equals: (o: { spec: string }) => o.spec === u.href,
		toString: () => u.href,
	};
}

function prefBranch(host: PluginHostServices, ctx: MozContext, root: string) {
	const full = (n: string) => root + n;
	const typed = (n: string, want: "string" | "number" | "boolean", label: string) => {
		const v = host.prefs.get(full(n));
		if (typeof v !== want) throw new Error(`NS_ERROR_UNEXPECTED: pref ${full(n)} is not a ${label}`);
		return v;
	};
	return {
		getBoolPref: (n: string, d?: boolean) =>
			host.prefs.get(full(n)) === undefined && d !== undefined ? d : typed(n, "boolean", "bool"),
		getIntPref: (n: string, d?: number) => (host.prefs.get(full(n)) === undefined && d !== undefined ? d : typed(n, "number", "int")),
		getStringPref: (n: string, d?: string) =>
			host.prefs.get(full(n)) === undefined && d !== undefined ? d : typed(n, "string", "string"),
		getCharPref: (n: string, d?: string) =>
			host.prefs.get(full(n)) === undefined && d !== undefined ? d : typed(n, "string", "string"),
		setBoolPref: (n: string, v: boolean) => host.prefs.set(full(n), !!v),
		setIntPref: (n: string, v: number) => host.prefs.set(full(n), Math.trunc(v)),
		setStringPref: (n: string, v: string) => host.prefs.set(full(n), String(v)),
		setCharPref: (n: string, v: string) => host.prefs.set(full(n), String(v)),
		getPrefType(n: string) {
			const v = host.prefs.get(full(n));
			return v === undefined ? 0 : typeof v === "string" ? PREF_STRING : typeof v === "number" ? PREF_INT : PREF_BOOL;
		},
		prefHasUserValue: (n: string) => host.prefs.get(full(n)) !== undefined,
		clearUserPref: (n: string) => host.prefs.clear(full(n)),
		/** observer: a function or { observe(subject, topic, data) }; data is the pref name relative to this branch */
		addObserver(domain: string, observer: ((...a: unknown[]) => void) | { observe(...a: unknown[]): void }) {
			const off = host.prefs.observe(full(domain), (name) => {
				const args = [null, "nsPref:changed", name.slice(root.length)];
				try {
					if (typeof observer === "function") observer(...args);
					else observer.observe(...args);
				} catch (e) {
					host.log("error", `pref observer threw: ${e}`, ctx.pluginId);
				}
			});
			ctx.track(off);
			offs.set(observer, off);
		},
		removeObserver(_domain: string, observer: object) {
			offs.get(observer)?.();
		},
		getBranch: (sub: string) => prefBranch(host, ctx, root + sub),
		getDefaultBranch: (sub: string) => prefBranch(host, ctx, root + sub),
	};
}
const offs = new WeakMap<object, () => void>();

export function createServices(ctx: MozContext) {
	const { host } = ctx;
	const wmListeners = new Set<object>();
	const windows = () => {
		const w = host.getMainWindow();
		return w ? [w] : [];
	};
	const observers = new Map<string, Set<{ observe(...a: unknown[]): void }>>();
	const services: Record<string, unknown> = {
		scriptloader: {
			loadSubScript: (url: string, target?: object | string) =>
				ctx.loadSubScript(url, typeof target === "object" ? target : undefined),
			loadSubScriptWithOptions: (url: string, opts?: { target?: object }) => ctx.loadSubScript(url, opts?.target),
		},
		prefs: prefBranch(host, ctx, ""),
		io: {
			newURI: (spec: string, _charset?: string, base?: { spec: string } | null) =>
				uriObject(base ? new URL(spec, base.spec).href : spec),
			newFileURI: (f: { path: string }) => uriObject(`file:///${f.path.replace(/\\/g, "/").replace(/^\//, "")}`),
			// zotero:// extensions plugins register (better-notes' zotero://note): kept, so registration works, but Zinc does not route
			// zotero:// links to them
			getProtocolHandler: (scheme: string) => protocolHandler(host, scheme),
			offline: false,
		},
		appinfo: {
			name: "Zotero",
			vendor: "Corporation for Digital Scholarship",
			ID: "zotero@zotero.org",
			version: ZOTERO_VERSION,
			platformVersion: PLATFORM_VERSION,
			OS: OS_NAME[platform()] ?? "Linux",
			processType: 0,
			inSafeMode: false,
		},
		vc: {
			compare: compareVersions,
			compareVersions,
		},
		locale: { appLocaleAsBCP47: "en-US", appLocalesAsBCP47: ["en-US"], requestedLocale: "en-US", requestedLocales: ["en-US"] },
		wm: {
			getMostRecentWindow: () => host.getMainWindow(),
			getMostRecentNonPBWindow: () => host.getMainWindow(),
			getEnumerator() {
				const list = windows();
				let i = 0;
				return {
					hasMoreElements: () => i < list.length,
					getNext: () => list[i++],
					[Symbol.iterator]: () => list[Symbol.iterator](),
				};
			},
			addListener: (l: object) => void wmListeners.add(l),
			removeListener: (l: object) => void wmListeners.delete(l),
		},
		ww: {
			getWindowEnumerator: () => (services.wm as { getEnumerator(): unknown }).getEnumerator(),
			openWindow: unsupported("Services.ww.openWindow"),
			get activeWindow() {
				return host.getMainWindow();
			},
		},
		obs: {
			addObserver(o: { observe(...a: unknown[]): void }, topic: string) {
				const set = observers.get(topic) ?? new Set();
				set.add(o);
				observers.set(topic, set);
				ctx.track(() => set.delete(o));
			},
			removeObserver: (o: { observe(...a: unknown[]): void }, topic: string) => void observers.get(topic)?.delete(o),
			notifyObservers(subject: unknown, topic: string, data?: string) {
				for (const o of [...(observers.get(topic) ?? [])]) o.observe(subject, topic, data);
			},
		},
		dirsvc: {
			get(key: string) {
				const dir = { ProfD: host.profileDir, ProfLD: host.profileDir, TmpD: hostInternals(host).tmpDir }[key];
				if (!dir) throw new Error(`Services.dirsvc.get(${key}) is not supported in Zinc`);
				return { path: dir, leafName: dir.split(/[\\/]/).pop(), clone: () => ({ path: dir }) };
			},
		},
		// dialogs go to Zinc's notifications; anything needing an answer declines
		prompt: {
			alert: (_w: unknown, title: string, text: string) => host.ui.notify(`${title ? `${title}: ` : ""}${text}`),
			confirm: () => false,
			confirmEx: () => 1,
			select: () => false,
			prompt: () => false,
		},
		strings: unsupported("Services.strings"),
		startup: {
			quit() {},
			restart() {},
			get wasSilentlyStarted() {
				return false;
			},
		},
	};
	return new Proxy(services, {
		get: (t, p) => (typeof p === "string" && !(p in t) ? unsupported(`Services.${p}`) : t[p as string]),
	});
}

/** well-known Mozilla modules that are easy to provide; anything else comes from host modules or an unsupported() stand-in */
function builtinModules(ctx: MozContext, services: unknown): Record<string, object> {
	const { host } = ctx;
	const defineLazyGetter = (obj: Record<string, unknown>, name: string, fn: () => unknown) =>
		Object.defineProperty(obj, name, {
			configurable: true,
			enumerable: true,
			get() {
				const v = fn.call(obj);
				Object.defineProperty(obj, name, { value: v, configurable: true, enumerable: true, writable: true });
				return v;
			},
		});
	return {
		"resource://gre/modules/Services.sys.mjs": { Services: services },
		"resource://gre/modules/Console.sys.mjs": {
			console: createConsole((level, message) => host.log(level, message, ctx.pluginId), ctx.raw),
		},
		"resource://gre/modules/XPCOMUtils.sys.mjs": {
			XPCOMUtils: {
				defineLazyGetter,
				defineLazyServiceGetter: (o: Record<string, unknown>, n: string) =>
					defineLazyGetter(o, n, () => unsupported(`service ${n}`)),
				defineLazyPreferenceGetter: (o: Record<string, unknown>, n: string, pref: string, def?: unknown) =>
					defineLazyGetter(o, n, () => host.prefs.get(pref) ?? def),
				generateQI: () => () => undefined,
			},
		},
		"resource://gre/modules/AppConstants.sys.mjs": {
			AppConstants: {
				platform: { WINNT: "win", Darwin: "macosx" }[OS_NAME[platform()] ?? ""] ?? "linux",
				MOZ_APP_NAME: "zotero",
				MOZ_APP_VERSION: ZOTERO_VERSION,
			},
		},
		"resource://gre/modules/AddonManager.sys.mjs": {
			AddonManager: {
				getAddonByID: async (id: string) => {
					const p = host.plugins().find((x) => x.id === id);
					return p ? { id: p.id, version: p.version, name: p.name, isActive: p.state === "started", type: "extension" } : null;
				},
				getAllAddons: async () => [],
				addAddonListener() {},
				removeAddonListener() {},
			},
		},
	};
}

export function createChromeUtils(ctx: MozContext, services: unknown) {
	const hi = hostInternals(ctx.host);
	const builtins = builtinModules(ctx, services);
	const warned = new Set<string>();
	const importESModule = (url: string) => {
		const mod = hi.modules.get(url) ?? builtins[url];
		if (mod) return mod;
		if (!warned.has(url)) {
			warned.add(url);
			ctx.host.log("warn", `module not provided by Zinc: ${url}`, ctx.pluginId);
		}
		return unsupported(url);
	};
	return {
		importESModule,
		/** legacy JSM import; second argument (a target object) receives the exports like Cu.import(url, scope) */
		import(url: string, scope?: Record<string, unknown>) {
			const m = importESModule(url);
			if (scope && m) Object.assign(scope, m);
			return m;
		},
		defineESModuleGetters(target: Record<string, unknown>, map: Record<string, string>) {
			for (const [name, url] of Object.entries(map))
				Object.defineProperty(target, name, {
					configurable: true,
					enumerable: true,
					get: () => (importESModule(url) as Record<string, unknown>)[name],
				});
		},
		defineLazyGetter: (obj: Record<string, unknown>, name: string, fn: () => unknown) =>
			(builtins["resource://gre/modules/XPCOMUtils.sys.mjs"] as any).XPCOMUtils.defineLazyGetter(obj, name, fn),
		registerWindowActor(name: string) {
			ctx.host.log("warn", `ChromeUtils.registerWindowActor(${name}) is ignored: Zinc has no per-frame actors`, ctx.pluginId);
		},
		unregisterWindowActor() {},
		generateQI: () => () => undefined,
	};
}

/** Components.classes/interfaces/utils/results plus the Cc/Ci/Cu/Cr aliases */
export function createComponents(ctx: MozContext, services: any, chromeUtils: ReturnType<typeof createChromeUtils>) {
	const hi = hostInternals(ctx.host);
	const addonStartup = {
		/** entries: ["content", pkg, uri] | ["locale", pkg, lang, uri] | ["skin", pkg, name, uri] | ["resource", name, uri] */
		registerChrome(_manifestURI: unknown, entries: string[][]) {
			const undo: (() => void)[] = [];
			for (const [kind, a, b, c] of entries) {
				if (kind === "content" && a && b) undo.push(hi.registerChrome("content", a, b));
				else if ((kind === "locale" || kind === "skin") && a && c) undo.push(hi.registerChrome(kind, a, c));
				else if (kind === "resource" && a && b) undo.push(hi.registerResource(a, b));
			}
			const destruct = () => void undo.splice(0).forEach((u) => u());
			ctx.track(destruct);
			return { destruct };
		},
	};
	const contracts: Record<string, unknown> = {
		"@mozilla.org/addons/addon-manager-startup;1": addonStartup,
		"@mozilla.org/appshell/window-mediator;1": services.wm,
		"@mozilla.org/network/io-service;1": services.io,
		"@mozilla.org/preferences-service;1": services.prefs,
		// legacy .properties bundles: none are loaded (plugins moved to Fluent), so a string comes back as its name; shutdown's
		// flushBundles() is a no-op
		"@mozilla.org/intl/stringbundle;1": {
			flushBundles() {},
			createBundle: () => ({
				GetStringFromName: (name: string) => name,
				formatStringFromName: (name: string) => name,
				getSimpleEnumeration: () => [][Symbol.iterator](),
			}),
		},
	};
	const classes = new Proxy({} as Record<string, unknown>, {
		get(_t, key) {
			if (typeof key !== "string") return undefined;
			const svc = contracts[key] ?? unsupported(`Cc["${key}"]`);
			return { getService: () => svc, createInstance: () => svc };
		},
	});
	const interfaces = new Proxy({} as Record<string, unknown>, {
		get: (_t, key) => (typeof key === "string" ? { name: key } : undefined),
	});
	const utils = {
		import: chromeUtils.import,
		importESModule: chromeUtils.importESModule,
		reportError: (e: unknown) => ctx.host.log("error", String(e instanceof Error ? (e.stack ?? e.message) : e), ctx.pluginId),
		now: () => performance.now(),
		isDeadWrapper: () => false,
		/** a DOM node's window (zotero-plugin-toolkit asks this of elements), a window itself, else the plugin's own global */
		getGlobalForObject(o: unknown): unknown {
			const x = o as { ownerDocument?: { defaultView?: unknown }; defaultView?: unknown; document?: unknown } | null;
			if (x && typeof x === "object") {
				if (x.ownerDocument?.defaultView) return x.ownerDocument.defaultView;
				if (x.defaultView) return x.defaultView;
				if (x.document && (x.document as { defaultView?: unknown }).defaultView === x) return x;
			}
			return ctx.global ?? ctx.host.getMainWindow();
		},
		cloneInto: (o: unknown) => o,
		exportFunction(fn: (...a: unknown[]) => unknown, target: Record<string, unknown>, opts?: { defineAs?: string }) {
			if (opts?.defineAs) target[opts.defineAs] = fn;
			return fn;
		},
		Sandbox: unsupported("Cu.Sandbox"),
	};
	const results = { NS_OK: 0, NS_ERROR_FAILURE: 0x80004005, NS_ERROR_NOT_AVAILABLE: 0x80040111, NS_ERROR_UNEXPECTED: 0x8000ffff };
	return { classes, interfaces, utils, results, Exception: Error, ID: (s: string) => s };
}
