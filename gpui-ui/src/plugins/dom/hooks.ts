// Process-wide hooks the DOM layer cannot know by itself. The integration step sets them once (configurePluginDom); every one is
// optional and the defaults are inert, so the DOM works standalone (tests, parsing, rendering).

export interface PluginDomHooks {
	/** Follow a link a plugin's UI clicked (<a href>); default: nothing. Only http(s)/mailto should reach a browser. */
	openUrl?(url: string): void;
	/** rootURI / resource:// / chrome:// -> absolute file path (PluginHostServices.resolveURI); lets <img src="chrome://..."> draw. */
	resolveURI?(uri: string): string | null;
	/** MozXULElement.insertFTLIfNeeded("x.ftl"): make a plugin's Fluent file known to document.l10n. */
	insertFTL?(file: string): void;
	/** Text of a stylesheet a plugin linked (<link rel="stylesheet" href>), or null; read synchronously from the plugin folder. */
	loadStylesheet?(href: string): string | null;
}

const hooks: PluginDomHooks = {};

/** Merge hooks in. Later calls override earlier ones key by key. */
export function configurePluginDom(h: PluginDomHooks): void {
	Object.assign(hooks, h);
}
export const domHooks = (): PluginDomHooks => hooks;
