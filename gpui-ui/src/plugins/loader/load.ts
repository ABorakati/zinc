// loadPlugin: unpack, read manifest/prefs/Fluent, check versions, evaluate bootstrap.js. runLifecycle: call the hooks.
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import {
	BOOTSTRAP_REASON,
	ZOTERO_VERSION,
	type BootstrapData,
	type BootstrapReason,
	type LifecycleHook,
	type LoadedPlugin,
	type LoadPlugin,
	type PluginEnv,
	type PluginHostServices,
	type RunLifecycle,
} from "../contract";
import { hostInternals } from "./host";
import { assertAllowedSource, dirToFileURI } from "./paths";
import { parsePrefsJs } from "./prefsjs";
import { createSandbox, type SandboxHandle } from "./sandbox";
import { incompatibility } from "./version";
import { unpackPlugin } from "./xpi";

/** what runLifecycle needs but the contract's signature does not pass: the host and the sandbox's cleanup */
const entries = new WeakMap<LoadedPlugin, { host: PluginHostServices; handle: SandboxHandle; ranStartup?: boolean }>();

/** every .ftl under <root>/locale/<lang>/ (the folders plugins ship Fluent strings in) */
function ftlFilesOf(root: string): string[] {
	const out: string[] = [];
	const loc = join(root, "locale");
	if (!existsSync(loc)) return out;
	for (const lang of readdirSync(loc, { withFileTypes: true })) {
		if (!lang.isDirectory()) continue;
		for (const f of readdirSync(join(loc, lang.name))) if (f.endsWith(".ftl")) out.push(join(loc, lang.name, f));
	}
	return out;
}

export interface LoadOptions {
	/** load even if the manifest's Zotero range excludes ZOTERO_VERSION (to exercise older plugins) */
	ignoreCompat?: boolean;
}

/** The contract's `LoadPlugin` plus an optional third argument. */
export const loadPlugin = async (xpiOrDir: string, env: PluginEnv, opts: LoadOptions = {}): Promise<LoadedPlugin> => {
	assertAllowedSource(xpiOrDir);
	const { host } = env;
	const hi = hostInternals(host);
	const { id, manifest, rootDir } = unpackPlugin(xpiOrDir, hi.unpackedRoot);
	const rootURI = dirToFileURI(rootDir);
	const handle = createSandbox(env, id);
	const plugin: LoadedPlugin = {
		id,
		version: manifest.version,
		name: manifest.name,
		source: xpiOrDir,
		rootDir,
		rootURI,
		manifest,
		sandbox: handle.sandbox,
		state: "loaded",
		prefDefaults: {},
		ftlFiles: [],
	};
	entries.set(plugin, { host, handle });
	hi.addPlugin(plugin);

	const why = opts.ignoreCompat ? null : incompatibility(manifest, ZOTERO_VERSION);
	if (why) {
		plugin.state = "incompatible";
		plugin.error = why;
		host.log("warn", `incompatible: ${why}`, id);
		return plugin;
	}

	// defaults and strings before any plugin code runs: startup reads its prefs straight away
	const prefsFile = join(rootDir, "prefs.js");
	if (existsSync(prefsFile)) {
		plugin.prefDefaults = parsePrefsJs(readFileSync(prefsFile, "utf8"));
		for (const [k, v] of Object.entries(plugin.prefDefaults)) host.prefs.setDefault(k, v);
	}
	plugin.ftlFiles = ftlFilesOf(rootDir);
	host.l10n.addFiles(id, plugin.ftlFiles);

	try {
		handle.sandbox.run(readFileSync(join(rootDir, "bootstrap.js"), "utf8"), `${rootURI}bootstrap.js`);
	} catch (e) {
		plugin.state = "failed";
		plugin.error = `bootstrap.js: ${e instanceof Error ? e.message : String(e)}`;
		host.log("error", plugin.error, id);
	}
	return plugin;
};
// type check: the extended function still satisfies the contract
void (loadPlugin satisfies LoadPlugin);

const dataOf = (p: LoadedPlugin): BootstrapData => ({ id: p.id, version: p.version, rootURI: p.rootURI, resourceURI: { spec: p.rootURI } });

const errText = (e: unknown) => (e instanceof Error ? (e.stack ?? e.message) : String(e));

export const runLifecycle: RunLifecycle = async (plugin, hook, reason) => {
	const entry = entries.get(plugin);
	if (!entry) throw new Error(`plugin ${plugin.id} was not loaded by loadPlugin`);
	const { host, handle } = entry;
	// whatever the plugin registered before it shut down or failed: drop it (managers, chrome registrations, timers)
	const cleanUp = () => {
		host.log("debug", "plugin shut down", plugin.id);
		hostInternals(host).firePluginShutdown(plugin.id);
		handle.dispose();
	};
	// incompatible or broken plugins never run code; a plugin whose startup threw may have registered things before it did
	if (plugin.state === "incompatible" || plugin.state === "failed") {
		if (hook === "shutdown" && entry.ranStartup) {
			entry.ranStartup = false;
			cleanUp();
		}
		return;
	}

	const call = (h: LifecycleHook, data: Parameters<typeof handle.sandbox.call>[1]) => handle.sandbox.call(h, data, reason);
	const fail = (e: unknown, fatal = true) => {
		plugin.error = errText(e);
		if (fatal) plugin.state = "failed";
		host.log("error", `${hook} failed: ${plugin.error}`, plugin.id);
	};
	const window = () => host.getMainWindow();

	switch (hook) {
		case "install":
			try {
				await call("install", dataOf(plugin));
			} catch (e) {
				fail(e);
			}
			return;
		case "startup":
			entry.ranStartup = true;
			try {
				await call("startup", dataOf(plugin));
				plugin.state = "started";
			} catch (e) {
				fail(e);
			}
			// no onMainWindowLoad here: as in Zotero, it is only for windows opened after startup. Plugins add themselves to the windows
			// already open from startup (make-it-red's addToAllWindows, the toolkit template's getMainWindows().map(onMainWindowLoad)),
			// so calling it as well would add their UI twice.
			return;
		case "onMainWindowLoad":
		case "onMainWindowUnload": {
			const w = window();
			if (plugin.state !== "started" || !w) return;
			try {
				await call(hook, { window: w });
			} catch (e) {
				fail(e, false); // the plugin keeps running without its window UI
			}
			return;
		}
		case "shutdown": {
			// "loaded" with ranStartup: a startup that never settled (awaiting something Zinc never resolves) still gets shut down
			if (plugin.state !== "started" && !(plugin.state === "loaded" && entry.ranStartup)) return;
			entry.ranStartup = false;
			// only when Zinc itself quits does the window go away first; a disabled/uninstalled plugin removes its UI from the open
			// windows in its own shutdown (as in Zotero, which does not call onMainWindowUnload then)
			const w = reason === BOOTSTRAP_REASON.APP_SHUTDOWN ? window() : null;
			if (w) {
				try {
					await call("onMainWindowUnload", { window: w });
				} catch (e) {
					fail(e, false);
				}
			}
			try {
				await call("shutdown", dataOf(plugin));
				plugin.state = "shutdown";
			} catch (e) {
				fail(e);
			}
			// whatever the plugin did, drop what it registered and its timers
			cleanUp();
			return;
		}
		case "uninstall":
			try {
				await call("uninstall", dataOf(plugin));
				plugin.state = "uninstalled";
			} catch (e) {
				fail(e);
			}
			return;
	}
};

/** Shut the plugin down (if running) and forget it. `reason` defaults to ADDON_DISABLE. */
export async function unloadPlugin(plugin: LoadedPlugin, reason: BootstrapReason = BOOTSTRAP_REASON.ADDON_DISABLE): Promise<void> {
	const entry = entries.get(plugin);
	if (!entry) return;
	await runLifecycle(plugin, "shutdown", reason);
	entry.handle.dispose();
	hostInternals(entry.host).removePlugin(plugin.id);
	entries.delete(plugin);
}
