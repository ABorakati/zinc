// The plugin system, assembled: one host (loader/), one Zotero object (zotero/) with the official APIs (managers/), and one main
// window (dom/) holding ZoteroPane / Zotero_Tabs stand-ins (window.ts), whose menu anchors feed the registry (menus.ts). The app
// (app.ts) and the headless check (scripts/shot-plugins.tsx) both start plugins through this.
//
// Order, as README.md describes: host -> Zotero -> managers -> DOM hooks -> main window -> Zotero init + ui ready -> load + startup.
// The main window exists and Zotero.uiReadyPromise has resolved before any startup runs: Zinc is already up when plugins start, so they
// are in the position of a plugin enabled while Zotero runs (they add their UI to the open window from startup).
import { readFileSync } from "node:fs";
import type { ItemRow } from "../contracts";
import {
	BOOTSTRAP_REASON,
	type BootstrapReason,
	type LoadedPlugin,
	type PluginDocument,
	type PluginEnv,
	type PluginHostOptions,
	type PluginHostServices,
	type PluginWindow,
	type ZoteroGlobal,
} from "./contract";
import { configurePluginDom, createPluginDocument, createPluginWindow } from "./dom/index";
import { createLocalizationClass, createPluginsApi, readerExtras, registerZoteroModules, windowStubs, zoteroStubs } from "./extras";
import {
	allowPluginSource,
	createConsole,
	createMozXULElement,
	createPluginHost,
	loadPlugin,
	runLifecycle,
	setMainWindow,
	unloadPlugin,
	type LoadOptions,
} from "./loader/index";
import { installManagers } from "./managers/index";
import { bridgeWindowMenus } from "./menus";
import { createWindowObjects } from "./window";
import { createZoteroGlobal, zoteroInternalsEx } from "./zotero/index";

export interface PluginSystemOptions extends PluginHostOptions {
	/** the list row of an item key, when the list has it (synchronous Zotero.Item for the selection) */
	rowOf?(key: string): ItemRow | undefined;
	/** folders plugins may be loaded from besides the corpus (the app's installed-plugins folder) */
	sourceRoots?: string[];
	/** wrap what plugin code sees as `Zotero` and the main window (scripts/shot-plugins.tsx logs missing properties this way) */
	wrapZotero?(z: ZoteroGlobal): ZoteroGlobal;
	wrapWindow?(w: PluginWindow): PluginWindow;
	/** a startup still pending after this long is reported and treated as started (default 20 s) */
	startupTimeoutMs?: number;
}

export interface PluginSystem {
	host: PluginHostServices;
	/** the Zotero object (unwrapped) */
	zotero: ZoteroGlobal;
	env: PluginEnv;
	window: PluginWindow;
	document: PluginDocument;
	load(source: string, opts?: LoadOptions): Promise<LoadedPlugin>;
	/** run startup (and install first when `install`); never throws: the outcome is in plugin.state / plugin.error */
	start(p: LoadedPlugin, reason?: BootstrapReason, install?: boolean): Promise<void>;
	/** shutdown and forget the plugin (its registrations go) */
	stop(p: LoadedPlugin, reason?: BootstrapReason): Promise<void>;
	/** shutdown, then the uninstall hook, then forget it */
	uninstall(p: LoadedPlugin): Promise<void>;
	plugins(): LoadedPlugin[];
	/** shut every plugin down (APP_SHUTDOWN) and detach the window */
	close(): Promise<void>;
}

export async function createPluginSystem(opts: PluginSystemOptions): Promise<PluginSystem> {
	const host = createPluginHost(opts);
	for (const r of opts.sourceRoots ?? []) allowPluginSource(r);
	const zotero = createZoteroGlobal(host);
	installManagers(zotero, host);

	const moz = createMozXULElement(host);
	configurePluginDom({
		openUrl: (url) => {
			if (/^(https?|mailto):/i.test(url)) host.ui.openUrl(url);
		},
		resolveURI: (uri) => host.resolveURI(uri),
		insertFTL: (file) => moz.insertFTLIfNeeded(file),
		loadStylesheet: (href) => {
			const path = host.resolveURI(href);
			try {
				return path ? readFileSync(path, "utf8") : null;
			} catch {
				return null;
			}
		},
	});

	zotero.Plugins = createPluginsApi(host);
	Object.assign(zotero.Reader as object, readerExtras());
	Object.assign(zotero, zoteroStubs());
	const Localization = createLocalizationClass(host, (f) => moz.insertFTLIfNeeded(f));
	// Zotero's own Fluent object; plugins add their files to it (linter: Zotero.ftl.addResourceIds)
	zotero.ftl = new Localization(["zotero.ftl"], true);
	const seenZotero = opts.wrapZotero?.(zotero) ?? zotero;
	registerZoteroModules(host, seenZotero);

	const document = createPluginDocument({ kind: "xul", l10n: host.l10n });
	const window = createPluginWindow(document, {
		Zotero: seenZotero,
		...createWindowObjects(zotero, host, document, opts),
		...windowStubs(host),
		Localization,
		console: createConsole((level, message) => host.log(level, message)),
	});
	const seenWindow = opts.wrapWindow?.(window) ?? window;
	setMainWindow(host, seenWindow);
	// document.defaultView is how plugin code often reaches the window: give it the same (possibly wrapped) object
	(document as unknown as { defaultView: PluginWindow }).defaultView = seenWindow;
	const unbridge = bridgeWindowMenus(document, host);

	// schema, libraries and collections in (Zotero.initializationPromise), then the UI is "ready" (Zotero.uiReadyPromise)
	const internals = zoteroInternalsEx(zotero);
	internals.markReady("init");
	await internals.ready;
	internals.markReady("ui");

	const env: PluginEnv = { host, zotero: seenZotero };
	const timeoutMs = opts.startupTimeoutMs ?? 20_000;

	async function start(p: LoadedPlugin, reason: BootstrapReason = BOOTSTRAP_REASON.APP_STARTUP, install = false) {
		if (p.state !== "loaded") return;
		if (install) await runLifecycle(p, "install", BOOTSTRAP_REASON.ADDON_INSTALL);
		let timer: ReturnType<typeof setTimeout> | undefined;
		const late = new Promise<"late">((r) => (timer = setTimeout(() => r("late"), timeoutMs)));
		const outcome = await Promise.race([runLifecycle(p, "startup", reason).then(() => "done" as const), late]);
		clearTimeout(timer);
		if (outcome === "late") {
			p.error = `startup had not finished after ${Math.round(timeoutMs / 1000)} s (waiting on something Zinc does not provide)`;
			host.log("warn", p.error, p.id);
		}
	}

	return {
		host,
		zotero,
		env,
		window,
		document,
		async load(source, o) {
			const p = await loadPlugin(source, env, o);
			// a privileged Firefox scope has Fluent's Localization as a global (linter uses it without going through the window)
			Object.defineProperty(p.sandbox.global, "Localization", { value: Localization, writable: true, configurable: true });
			return p;
		},
		start,
		stop: (p, reason = BOOTSTRAP_REASON.ADDON_DISABLE) => unloadPlugin(p, reason),
		async uninstall(p) {
			const reason = BOOTSTRAP_REASON.ADDON_UNINSTALL;
			try {
				await runLifecycle(p, "shutdown", reason);
				await runLifecycle(p, "uninstall", reason);
			} catch {
				// not (or no longer) loaded by this system: nothing to run
			}
			await unloadPlugin(p, reason);
		},
		plugins: () => host.plugins(),
		async close() {
			for (const p of host.plugins()) await unloadPlugin(p, BOOTSTRAP_REASON.APP_SHUTDOWN);
			unbridge();
			setMainWindow(host, null);
			(window.close as (() => void) | undefined)?.();
		},
	};
}
