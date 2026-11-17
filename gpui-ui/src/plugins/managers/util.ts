// Helpers shared by the managers: per-plugin registration tracking and Fluent text lookup.
import type { PluginHostServices } from "../contract";

/** Undo functions per plugin; `drop` runs them all when the plugin shuts down. */
export class Registrations {
	private byPlugin = new Map<string, Set<() => void>>();
	add(pluginId: string, undo: () => void): () => void {
		let set = this.byPlugin.get(pluginId);
		if (!set) this.byPlugin.set(pluginId, (set = new Set()));
		const once = () => {
			if (set!.delete(once)) undo();
		};
		set.add(once);
		return once;
	}
	drop(pluginId: string): void {
		const set = this.byPlugin.get(pluginId);
		this.byPlugin.delete(pluginId);
		for (const undo of [...(set ?? [])]) {
			try {
				undo();
			} catch {
				/* best effort: one failing undo must not keep the rest */
			}
		}
	}
	count(pluginId: string): number {
		return this.byPlugin.get(pluginId)?.size ?? 0;
	}
}

/** Display text of a Fluent id: its label (menus), else its value; `fallback` when no file defines it. */
export function l10nText(host: PluginHostServices, id: string | undefined, args?: Record<string, unknown>, fallback = id ?? ""): string {
	if (!id) return fallback;
	try {
		const m = host.l10n.format(id, args);
		return m?.attributes.label ?? m?.value ?? m?.attributes.title ?? fallback;
	} catch {
		return fallback;
	}
}

/** Call a plugin callback; its exceptions (or rejections) are logged, never thrown into Zinc's UI. */
export function guard<A extends unknown[]>(
	host: PluginHostServices,
	pluginId: string,
	what: string,
	fn: ((...a: A) => unknown) | undefined,
	...args: A
): unknown {
	if (typeof fn !== "function") return undefined;
	const fail = (e: unknown) => host.log("error", `${what}: ${e instanceof Error ? e.message : String(e)}`, pluginId);
	try {
		const r = fn(...args);
		if (r && typeof (r as Promise<unknown>).then === "function") (r as Promise<unknown>).catch(fail);
		return r;
	} catch (e) {
		fail(e);
		return undefined;
	}
}

/** A DOM-like event for the handlers plugins pass (command, popupshowing). */
export function makeEvent(type: string, target: unknown = null) {
	let prevented = false;
	return {
		type,
		target,
		currentTarget: target,
		bubbles: false,
		get defaultPrevented() {
			return prevented;
		},
		preventDefault: () => {
			prevented = true;
		},
		stopPropagation: () => {},
	};
}

export const isObject = (v: unknown): v is Record<string, any> => typeof v === "object" && v !== null;

/**
 * The id to file a registration under: the pluginID the plugin passed when it names a loaded plugin, else the plugin whose sandbox
 * created `value` (a handler or the options object: each sandbox has its own Function and Object, so instanceof tells them apart).
 * zotero-plugin-toolkit passes its own default id ("zotero-plugin-toolkit@windingwind.com") when a plugin did not configure it;
 * without this its entries would outlive the plugin.
 */
export function ownerId(host: PluginHostServices, pluginID: string, value: unknown): string {
	const plugins = host.plugins?.() ?? [];
	if (plugins.some((p) => p.id === pluginID) || (typeof value !== "function" && !isObject(value))) return pluginID;
	for (const p of plugins) {
		const ctor = (typeof value === "function" ? p.sandbox?.global?.Function : p.sandbox?.global?.Object) as
			(new () => unknown) | undefined;
		if (typeof ctor === "function" && value instanceof ctor) return p.id;
	}
	return pluginID;
}
