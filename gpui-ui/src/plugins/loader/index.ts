// Plugin loader: host services, .xpi unpacking, the per-plugin node:vm sandbox and the bootstrap lifecycle.
import type { PluginHostServices, PluginWindow } from "../contract";
import { hostInternals } from "./host";

export { createConsole } from "./console";
export { createPluginHost, hostInternals, type HostInternals } from "./host";
export { loadPlugin, runLifecycle, unloadPlugin, type LoadOptions } from "./load";
export { allowPluginSource, defaultCorpusDir, defaultWorkDir } from "./paths";
export { parsePrefsJs } from "./prefsjs";
export { compareVersions, incompatibility } from "./version";

/** Set (or clear) the window host.getMainWindow() returns; run onMainWindowLoad/Unload hooks after calling this. */
export function setMainWindow(host: PluginHostServices, window: PluginWindow | null): void {
	hostInternals(host).setMainWindow(window);
}

/** Make a module available to ChromeUtils.importESModule(url) in every plugin (e.g. the zotero layer's HiddenBrowser stub). */
export function registerModule(host: PluginHostServices, url: string, exports: object): void {
	hostInternals(host).registerModule(url, exports);
}

/**
 * `MozXULElement` for the window object / main-window scripts: insertFTLIfNeeded("x.ftl") registers the named Fluent file from any
 * plugin's locale folder. Pass it in `extra` of createPluginWindow.
 */
export function createMozXULElement(host: PluginHostServices) {
	const hi = hostInternals(host);
	return {
		insertFTLIfNeeded(file: string) {
			let paths = hi.findFtl(file);
			if (!paths.length) {
				// plugins that never called registerChrome(locale): look in their own locale/<lang>/ folders
				paths = host.plugins().flatMap((p) => p.ftlFiles.filter((f) => f.endsWith(`${file}`)));
			}
			if (paths.length) host.l10n.addFiles("", paths);
		},
	};
}
